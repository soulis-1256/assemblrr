use std::net::TcpListener;
use std::process::{Command, Output};

use tempfile::TempDir;

fn free_port() -> u16 {
    TcpListener::bind(("127.0.0.1", 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

struct IsolatedDaemon {
    dir: TempDir,
    port: u16,
}

impl IsolatedDaemon {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
            port: free_port(),
        }
    }

    fn cli(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_assemblrr"));
        cmd.current_dir(self.dir.path())
            .env("ASSEMBLRR_PORT", self.port.to_string())
            .env("ASSEMBLRR_CONFIG", self.dir.path().join("test config.toml"))
            .env("ASSEMBLRR_STATE_DIR", self.dir.path().join("test state"))
            .env("HTTP_PROXY", "http://127.0.0.1:1")
            .env("NO_PROXY", "");
        cmd
    }

    fn run(&self, args: &[&str], expected: i32) -> Output {
        let out = self.cli().args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(expected), "{args:?}: {out:?}");
        out
    }
}

impl Drop for IsolatedDaemon {
    fn drop(&mut self) {
        if self.dir.path().join("test state/daemon.token").exists() {
            let _ = self.cli().args(["daemon", "stop"]).output();
        }
    }
}

#[test]
fn cli_manages_an_isolated_daemon_without_touching_docker() {
    let daemon = IsolatedDaemon::new();
    daemon.run(&["daemon", "status"], 1);
    daemon.run(&["daemon", "up"], 0);
    let path = daemon.dir.path().join("test state/daemon.token");
    let token = std::fs::read(&path).unwrap();
    daemon.run(&["daemon", "start"], 0);
    daemon.run(&["daemon", "status"], 0);

    // Flags after nested commands take priority over environment defaults.
    daemon.run(&["daemon", "status", "--state-dir", "wrong state"], 1);
    daemon.run(&["daemon", "down", "--state-dir", "wrong state"], 1);
    let other = free_port().to_string();
    daemon.run(&["daemon", "up", "--port", &other], 1);
    assert_eq!(std::fs::read(&path).unwrap(), token);
    daemon.run(&["daemon", "status"], 0);

    // Top-level aliases address the stack. With no config both should
    // cleanly fail and leave the daemon available.
    for action in ["up", "down"] {
        let out = daemon.run(&[action], 1);
        assert!(String::from_utf8_lossy(&out.stderr).contains("not configured"));
    }
    daemon.run(&["daemon", "down"], 0);
    assert!(!path.exists());
    daemon.run(&["daemon", "down"], 0);
    daemon.run(&["daemon", "start"], 0);
    daemon.run(&["daemon", "stop"], 0);
    daemon.run(&["daemon", "status"], 1);
}

#[test]
fn cli_reports_startup_errors_and_rejects_port_zero() {
    let daemon = IsolatedDaemon::new();
    daemon.run(&["daemon", "start", "--port", "0"], 2);
    std::fs::write(daemon.dir.path().join("bad.toml"), "invalid [").unwrap();
    let out = daemon.run(&["--config", "bad.toml", "daemon", "up"], 1);
    assert!(String::from_utf8_lossy(&out.stderr).contains("bad.toml"));
    assert!(!daemon.dir.path().join("test state/daemon.token").exists());
    let help = daemon.run(&["daemon", "--help"], 0);
    let text = String::from_utf8_lossy(&help.stdout);
    assert!(text.contains("alias: up") && text.contains("alias: down"));

    let top_help = daemon.run(&["--help"], 0);
    let top_text = String::from_utf8_lossy(&top_help.stdout);
    assert!(top_text.contains("tui") && top_text.contains("setup") && top_text.contains("logs"));

    // Non-interactive invocations of the TUI fail fast with a clear TTY message.
    let no_tty = daemon.run(&[], 1);
    assert!(String::from_utf8_lossy(&no_tty.stderr).contains("TTY"));
}
