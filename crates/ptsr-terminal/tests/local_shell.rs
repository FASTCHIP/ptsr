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
        b"Write-Output ('PTSR_PTY_RESULT_' + (12*17))\r",
    );
}
#[cfg(windows)]
fn wait_for_line(
    screen: &mut vt100::Parser<ptsr_model::terminal_replies::TerminalReplies>,
    rx: &mpsc::Receiver<Vec<u8>>,
    pty: &mut LocalPty,
    text: &str,
) {
    // A prompt or an echo may precede ConPTY's cursor-position request.
    // Drain the redraw and answer reports before queuing the next input.
    let until = Instant::now() + Duration::from_secs(8);
    let quiet = Duration::from_millis(250);
    loop {
        let remaining = until.saturating_duration_since(Instant::now());
        assert!(!remaining.is_zero(), "local terminal did not settle");
        let ready = screen.screen().contents().replace('\n', "").contains(text);
        let wait = if ready {
            quiet.min(remaining)
        } else {
            remaining
        };
        match rx.recv_timeout(wait) {
            Ok(chunk) => {
                screen.process(&chunk);
                let answers = screen.callbacks_mut().take();
                if !answers.is_empty() {
                    pty.write_input(&answers).unwrap();
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) if ready && wait == quiet => return,
            Err(_) => panic!("local terminal did not finish prompt or input echo"),
        }
    }
}
fn exercise_shell(shell: LocalShell, commands: &[u8]) {
    let variant = std::env::var("PTSR_LOCAL_PROBE").unwrap_or_default();
    let commands: &[u8] = if variant == "expr" {
        b"'PTSR_PTY_RESULT_' + (12*17)\r"
    } else {
        commands
    };
    let scratch = tempfile::tempdir().unwrap();
    let mut pty = LocalPty::open(
        shell,
        TerminalSize::new(80, 24).unwrap(),
        if variant == "cwd" {
            None
        } else {
            Some(scratch.path())
        },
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
    if variant != "late" {
        pty.resize(new_size).unwrap();
        assert_eq!(pty.size().unwrap(), new_size);
    }
    let mut screen = vt100::Parser::new_with_callbacks(
        new_size.rows().try_into().unwrap(),
        new_size.cols().try_into().unwrap(),
        0,
        ptsr_model::terminal_replies::TerminalReplies::default(),
    );
    #[cfg(windows)]
    {
        wait_for_line(&mut screen, &rx, &mut pty, ">");
        if variant == "late" {
            pty.resize(new_size).unwrap();
            assert_eq!(pty.size().unwrap(), new_size);
        }
        if matches!(shell, LocalShell::PlatformDefault) {
            let line = commands.strip_suffix(b"\r").unwrap();
            if variant == "keys" {
                for ch in line {
                    pty.write_input(&[*ch]).unwrap();
                    std::thread::sleep(Duration::from_millis(32));
                }
            } else {
                pty.write_input(line).unwrap();
            }
            wait_for_line(
                &mut screen,
                &rx,
                &mut pty,
                std::str::from_utf8(line).unwrap(),
            );
            pty.write_input(b"\r").unwrap();
        } else {
            pty.write_input(commands).unwrap();
        }
    }
    #[cfg(not(windows))]
    pty.write_input(commands).unwrap();
    let marker = format!("PTSR_PTY_RESULT_{}", 12 * 17);
    assert!(!String::from_utf8_lossy(commands).contains(&marker));
    let deadline = Instant::now() + Duration::from_secs(if variant == "long" { 55 } else { 12 });
    let mut transcript = Vec::new();
    while !transcript
        .windows(marker.len())
        .any(|x| x == marker.as_bytes())
    {
        let remain = deadline.saturating_duration_since(Instant::now());
        assert!(
            !remain.is_zero(),
            "owned local PTY did not produce the computed marker"
        );
        let chunk = rx.recv_timeout(remain).unwrap_or_else(|_| {
            let raw = String::from_utf8_lossy(&transcript);
            let drawn = screen.screen().contents();
            let flags = [
                "\x1b[6n",
                "\x1b[c",
                "PS ",
                ">",
                "Write-Output",
                "PTSR_PTY_RESULT_",
                "204",
                "12*17))",
                "\r\n",
                "error",
                "[Y]",
                "Exception",
                "\x1b[?",
                "\x1b[0c",
                "\x1b[>c",
                "\x1b]",
                "\x1b[?6n",
                "\x1b[5n",
                "\x1b[?25h",
                "\x1b[?9001h",
            ];
            let mask = |s: &str| {
                flags
                    .iter()
                    .enumerate()
                    .fold(0u32, |v, (i, x)| v | (u32::from(s.contains(x)) << i))
            };
            panic!(
                "PTY_STATS {} {} {} {} {} {}",
                u8::from(drawn.contains(&marker)),
                drawn.lines().count(),
                raw.matches('\r').count(),
                transcript.len(),
                mask(&raw),
                mask(&drawn)
            );
        });
        screen.process(&chunk);
        let answers = screen.callbacks_mut().take();
        if !answers.is_empty() {
            pty.write_input(&answers).unwrap();
        }
        transcript.extend(chunk);
        assert!(transcript.len() < 256 * 1024);
    }
    #[cfg(windows)]
    pty.write_input(b"exit 7\r").unwrap();
    #[cfg(not(windows))]
    pty.write_input(b"exit 7\n").unwrap();
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        if let Some(code) = pty.try_exit().unwrap() {
            assert_eq!(code, 7);
            break;
        }
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(20));
    }
    pty.close().unwrap();
    pty.close().unwrap();
    drop(pty);
    drop(rx);
    reader_thread.join().unwrap();
}
