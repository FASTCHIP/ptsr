//! PipeWire CLI backend. Only explicit, serial-bound local nodes are offered.
//! No default target, daemon startup or reconnect to a replacement device.
use super::{AudioDevices, Direction, Port};
use serde_json::Value;
use std::{
    io::{Read, Write},
    process::{Child, Command, Stdio},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};
const DUMP: &str = "/usr/bin/pw-dump";
const CAT: &str = "/usr/bin/pw-cat";
#[derive(Clone, Debug, Eq, PartialEq)]
struct Node {
    serial: u64,
    name: String,
    label: String,
    input: bool,
}
fn nodes(bytes: &[u8]) -> Option<Vec<Node>> {
    let rows: Value = serde_json::from_slice(bytes).ok()?;
    let mut list = Vec::new();
    for row in rows.as_array()? {
        if row.get("type").and_then(Value::as_str) != Some("PipeWire:Interface:Node") {
            continue;
        }
        let Some(p) = row.pointer("/info/props") else {
            continue;
        };
        let input = match p.get("media.class").and_then(Value::as_str) {
            Some("Audio/Sink") => false,
            Some("Audio/Source") => true,
            _ => continue,
        };
        let Some(name) = p.get("node.name").and_then(Value::as_str) else {
            continue;
        };
        let Some(serial) = p.get("object.serial").and_then(Value::as_u64) else {
            continue;
        };
        if name.ends_with(".monitor") {
            continue;
        }
        if serial == 0
            || name.is_empty()
            || name.len() > 240
            || name.chars().any(char::is_control)
            || list.iter().any(|e: &Node| e.serial == serial)
        {
            return None;
        }
        let desc = p
            .get("node.description")
            .and_then(Value::as_str)
            .unwrap_or(name);
        if desc.chars().any(char::is_control) || desc.len() > 200 {
            continue;
        }
        list.push(Node {
            serial,
            name: name.into(),
            label: format!("{desc} · #{serial}"),
            input,
        });
        if list.len() > 128 {
            return None;
        }
    }
    Some(list)
}
fn local(path: &str) -> Option<Command> {
    use std::os::unix::fs::MetadataExt;
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")?;
    let dir = std::path::Path::new(&runtime);
    let meta = dir.symlink_metadata().ok()?;
    if !dir.is_absolute() || !meta.is_dir() || meta.mode() & 0o077 != 0 {
        return None;
    }
    let mut cmd = Command::new(path);
    cmd.env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("XDG_RUNTIME_DIR", runtime)
        .env("LANG", "C.UTF-8")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    Some(cmd)
}
fn scan() -> Option<Vec<Node>> {
    if !std::path::Path::new(CAT).is_file() {
        return None;
    }
    const MAX: u64 = 4 * 1024 * 1024;
    let mut child = local(DUMP)?
        .args(["-N", "-r", "pipewire-0"])
        .stdout(Stdio::piped())
        .spawn()
        .ok()?;
    let mut input = child.stdout.take()?.take(MAX + 1);
    let Ok(reader) = thread::Builder::new()
        .name("ptsr-pw-list".into())
        .spawn(move || {
            let mut b = Vec::new();
            input.read_to_end(&mut b).ok()?;
            Some(b)
        })
    else {
        let _ = child.kill();
        let _ = child.wait();
        return None;
    };
    let start = Instant::now();
    let ok = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None) if start.elapsed() < Duration::from_secs(3) => {
                thread::sleep(Duration::from_millis(10))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break false;
            }
        }
    };
    let b = reader.join().ok()??;
    if !ok || b.len() as u64 > MAX {
        return None;
    }
    nodes(&b)
}
struct Stream {
    child: Child,
    pump: Option<thread::JoinHandle<()>>,
}
impl Drop for Stream {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(h) = self.pump.take() {
            let _ = h.join();
        }
    }
}
fn connect(port: Arc<Port>, node: Node) -> Option<Stream> {
    if !port.active() || !scan()?.contains(&node) || !port.active() {
        return None;
    }
    let mut cmd = local(CAT)?;
    cmd.args([
        "-R",
        "pipewire-0",
        "--target",
        &node.serial.to_string(),
        "--format",
        "f32",
        "--latency",
        "30ms",
        "-P",
        "{ node.dont-reconnect = true node.dont-fallback = true }",
    ]);
    if node.input {
        cmd.args(["--record", "--channels", "1", "--rate", "16000", "-"])
            .stdout(Stdio::piped());
    } else {
        cmd.args(["--playback", "--channels", "2", "--rate", "48000", "-"])
            .stdin(Stdio::piped());
    }
    let mut stream = Stream {
        child: cmd.spawn().ok()?,
        pump: None,
    };
    let input = stream.child.stdout.take();
    let output = stream.child.stdin.take();
    stream.pump = Some(
        thread::Builder::new()
            .name("ptsr-pw-stream".into())
            .spawn(move || {
                while port.active() && !port.callbacks_ready() {
                    thread::sleep(Duration::from_millis(2));
                }
                if let Some(mut mic) = input {
                    let mut raw = [0u8; 640];
                    let mut block = [0f32; 160];
                    while port.active() && mic.read_exact(&mut raw).is_ok() {
                        for (v, b) in block.iter_mut().zip(raw.as_chunks::<4>().0) {
                            *v = f32::from_le_bytes(*b);
                        }
                        if port.active() {
                            let _ = port.record(&block);
                        }
                    }
                } else if let Some(mut speaker) = output {
                    let mut raw = [0u8; 3840];
                    let mut block = [0f32; 960];
                    while port.active() {
                        port.render(&mut block);
                        for (b, v) in raw.as_chunks_mut::<4>().0.iter_mut().zip(&block) {
                            *b = v.to_le_bytes();
                        }
                        if !port.active() || speaker.write_all(&raw).is_err() {
                            break;
                        }
                    }
                }
                if port.active() {
                    port.fail();
                }
            })
            .ok()?,
    );
    Some(stream)
}
pub(crate) fn discover() -> AudioDevices {
    let mut routes = AudioDevices::default();
    for node in scan().unwrap_or_default() {
        let direction = if node.input {
            Direction::Capture
        } else {
            Direction::Playback
        };
        let label = node.label.clone();
        routes.register(
            direction,
            &label,
            Arc::new(move |port| {
                let target = node.clone();
                port.spawn_owner(move |port| connect(port.clone(), target))
                    .is_some()
            }),
        );
    }
    routes
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn explicit_nodes_are_not_default_or_monitors() {
        let data=br#"[{"type":"PipeWire:Interface:Node","info":{"props":{"object.serial":12,"media.class":"Audio/Source","node.name":"mic"}}},{"type":"PipeWire:Interface:Node","info":{"props":{"object.serial":13,"media.class":"Audio/Source","node.name":"output.monitor"}}}]"#;
        let found = nodes(data).unwrap();
        assert_eq!(found.len(), 1);
        assert!(found[0].input);
        assert_eq!(found[0].serial, 12);
    }
}
