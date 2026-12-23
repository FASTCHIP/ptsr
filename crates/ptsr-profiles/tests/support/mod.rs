//! Re-exec only the selected case, with no inherited desktop service or state.
use std::{env, fs, process::Command};

pub fn child(available: bool) -> bool {
    let name = std::thread::current().name().unwrap().to_owned();
    if let Some(selected) = env::var_os("PTSR_QA_PRIVATE_TEST") {
        assert_eq!(selected.to_str(), Some(name.as_str()));
        let home = env::current_dir().unwrap();
        assert_eq!(env::var_os("HOME").unwrap(), home.as_os_str());
        if available {
            let prefix = format!("unix:path={}/bus,", home.display());
            assert!(
                env::var("DBUS_SESSION_BUS_ADDRESS")
                    .unwrap()
                    .starts_with(&prefix)
            );
        } else {
            assert!(env::var_os("DBUS_SESSION_BUS_ADDRESS").is_none());
        }
        return true;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    let exe = env::current_exe().unwrap();
    let mut cmd = if available {
        // No default session config, service activation, or inherited session environment.
        let path = dir.to_str().unwrap();
        assert!(
            path.bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"/.-_".contains(&c))
        );
        fs::write(dir.join("bus.conf"),format!(r#"<busconfig><type>session</type><listen>unix:path={path}/bus</listen><auth>EXTERNAL</auth><policy context="default"><allow user="*"/><allow send_destination="*"/><allow receive_sender="*"/><allow own="*"/></policy></busconfig>"#)).unwrap();
        let mut run = Command::new("/usr/bin/dbus-run-session");
        run.args([
            "--config-file=bus.conf",
            "--",
            "/usr/bin/python3",
            "-I",
            "-B",
            "-c",
            include_str!("keyring.py"),
        ])
        .arg(&exe);
        run
    } else {
        Command::new(exe)
    };
    cmd.env_clear()
        .current_dir(&dir)
        .env("HOME", &dir)
        .env("TMPDIR", &dir)
        .env("PATH", "/usr/bin:/bin")
        .env("LANG", "C.UTF-8")
        .env("PTSR_QA_PRIVATE_TEST", &name);
    for key in [
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_RUNTIME_DIR",
        "XDG_CACHE_HOME",
        "XDG_STATE_HOME",
    ] {
        let p = dir.join(key);
        fs::create_dir(&p).unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o700)).unwrap();
        cmd.env(key, p);
    }
    let result = cmd
        .args(["--exact", &name, "--test-threads=1"])
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "private test {name}: {}",
        result.status
    );
    let row = format!("test {name} ... ok");
    assert_eq!(
        String::from_utf8_lossy(&result.stdout)
            .lines()
            .filter(|s| *s == row)
            .count(),
        1
    );
    false
}
