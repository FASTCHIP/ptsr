use ptsr_terminal::{LocalPty, LocalShell, TerminalSize};
use std::io::Read;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

#[test]
fn invalid_terminal_size_fails_before_process_creation() {
    assert!(TerminalSize::new(0, 24).is_err());
    assert!(TerminalSize::new(80, 0).is_err());
    assert!(TerminalSize::new(u16::MAX, 1).is_err());
}

#[test]
fn interactive_shell_outputs_computed_value_and_resizes() {
    #[cfg(windows)]
    exercise_shell(
        LocalShell::Cmd,
        b"set /a PORTNUM=12*17\recho PTSR_PTY_RESULT_%PORTNUM%\r",
    );
    #[cfg(not(windows))]
    exercise_shell(
        LocalShell::PlatformDefault,
        b"printf 'PTSR_PTY_RESULT_%s\\n' $((12*17))\n",
    );
}
#[cfg(windows)]
#[test]
fn default_powershell_draws_its_prompt_and_executes_interactive_input() {
    exercise_shell(
        LocalShell::PlatformDefault,
        // Test the shell, not cold command discovery on Windows CI.
        b"'PTSR_PTY_RESULT_' + (12*17)\r",
    );
}

fn has_result_line(rendered: &str, marker: &str) -> bool {
    rendered.lines().any(|line| line.trim_end() == marker)
}

#[test]
fn result_is_a_rendered_line_not_command_echo_or_contiguous_pty_bytes() {
    let mut screen = vt100::Parser::default();
    let marker = "PTSR_PTY_RESULT_204";
    screen.process(b"PS> echo PTSR_PTY_RESULT_204\x0d\n");
    assert!(!has_result_line(&screen.screen().contents(), marker));
    // A redraw can split the result with cursor movements or style changes.
    screen.process(b"PTSR_PTY_RESULT_205\x1b[D");
    screen.process(b"\x1b[32m4\x1b[0m\x0d\n");
    assert!(has_result_line(&screen.screen().contents(), marker));
}

fn exercise_shell(shell: LocalShell, commands: &[u8]) {
    let scratch = tempfile::tempdir().unwrap();
    let mut pty = LocalPty::open(
        shell,
        TerminalSize::new(80, 24).unwrap(),
        Some(scratch.path()),
    )
    .unwrap();
    let mut reader = pty.take_output().unwrap();
    assert!(pty.take_output().is_err());
    let (tx, rx) = mpsc::channel();
    let reader_thread = thread::spawn(move || {
        let mut data = [0; 2048];
        loop {
            match reader.read(&mut data) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if tx.send(data[..n].to_vec()).is_err() {
                        break;
                    }
                }
            }
        }
    });
    let new_size = TerminalSize::new(104, 35).unwrap();
    pty.resize(new_size).unwrap();
    assert_eq!(pty.size().unwrap(), new_size);
    let mut screen = vt100::Parser::new_with_callbacks(
        new_size.rows().try_into().unwrap(),
        new_size.cols().try_into().unwrap(),
        0,
        ptsr_model::terminal_replies::TerminalReplies::default(),
    );
    #[cfg(windows)]
    {
        let until = Instant::now() + Duration::from_secs(8);
        while !screen.screen().contents().contains('>') {
            let chunk = rx
                .recv_timeout(until.saturating_duration_since(Instant::now()))
                .expect("initial local shell prompt");
            screen.process(&chunk);
            let answers = screen.callbacks_mut().take();
            if !answers.is_empty() {
                pty.write_input(&answers).unwrap();
            }
        }
    }
    #[cfg(windows)]
    if matches!(shell, LocalShell::PlatformDefault) {
        // Answer terminal queries during editing before pressing Enter.
        let line = commands.strip_suffix(b"\r").unwrap();
        pty.write_input(line).unwrap();
        let until = Instant::now() + Duration::from_secs(8);
        while !screen
            .screen()
            .contents()
            .replace('\n', "")
            .contains(std::str::from_utf8(line).unwrap())
        {
            let chunk = rx
                .recv_timeout(until.saturating_duration_since(Instant::now()))
                .expect("PowerShell input echo");
            screen.process(&chunk);
            let answers = screen.callbacks_mut().take();
            if !answers.is_empty() {
                pty.write_input(&answers).unwrap();
            }
        }
        pty.write_input(b"\r").unwrap();
    } else {
        pty.write_input(commands).unwrap();
    }
    #[cfg(not(windows))]
    pty.write_input(commands).unwrap();
    let marker = format!("PTSR_PTY_RESULT_{}", 12 * 17);
    assert!(!String::from_utf8_lossy(commands).contains(&marker));
    // A redraw can split the result across multiple writes and escape sequences.
    // Keep serving cursor/attribute queries even while the child is exiting.
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut exiting = false;
    let mut received = 0;
    loop {
        let remain = deadline.saturating_duration_since(Instant::now());
        assert!(
            !remain.is_zero(),
            "PTY timeout: exiting={exiting}, bytes={received}"
        );
        if exiting && let Some(code) = pty.try_exit().unwrap() {
            assert_eq!(code, 7);
            break;
        }
        let wait = if exiting {
            remain.min(Duration::from_millis(50))
        } else {
            remain
        };
        match rx.recv_timeout(wait) {
            Ok(chunk) => {
                received += chunk.len();
                assert!(received < 256 * 1024);
                screen.process(&chunk);
                let answers = screen.callbacks_mut().take();
                if !answers.is_empty() {
                    pty.write_input(&answers).unwrap();
                }
                if !exiting && has_result_line(&screen.screen().contents(), &marker) {
                    pty.write_input(if cfg!(windows) {
                        b"exit 7\r"
                    } else {
                        b"exit 7\n"
                    })
                    .unwrap();
                    exiting = true;
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => (),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                assert!(exiting, "PTY closed before the computed result");
                thread::sleep(Duration::from_millis(10));
            }
        }
    }
    pty.close().unwrap();
    pty.close().unwrap();
    drop(pty);
    drop(rx);
    reader_thread.join().unwrap();
}
