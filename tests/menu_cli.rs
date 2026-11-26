use serde_json::{Value, json};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        // Keep the path short enough for macOS Unix sockets.
        let path = PathBuf::from(format!(
            "/tmp/vpn-menu-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn json(&self, args: &[&str]) -> Value {
        let output = Command::new(env!("CARGO_BIN_EXE_vpn"))
            .args(args)
            .env("VPN_STATE_DIR", &self.0)
            .env("VPN_PROFILES_DIR", &self.0)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn gui_install_leaves_an_existing_path_alone() {
    let fixture = Fixture::new();
    let applications = fixture.0.join("Applications");
    fs::create_dir(&applications).unwrap();
    let app = applications.join("VPN Menu.app");
    // Even a broken symlink must not be overwritten by the installer.
    std::os::unix::fs::symlink("elsewhere", &app).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_vpn"))
        .args(["gui", "install", "--archive", "/does-not-exist.zip"])
        .env("HOME", &fixture.0)
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(fs::read_link(&app).unwrap(), PathBuf::from("elsewhere"));
}

#[test]
fn profiles_and_disconnected_status() {
    let fixture = Fixture::new();
    for file in ["z.ovpn", "a.ovpn", "a.ovpn.bak", "invalid name.ovpn"] {
        File::create(fixture.0.join(file)).unwrap();
    }
    assert_eq!(fixture.json(&["profiles"]), json!(["a", "z"]));
    assert_eq!(
        fixture.json(&["status", "--json"]),
        json!({"state": "disconnected"})
    );
}

#[test]
fn status_respects_lock_then_reports_management_state() {
    let fixture = Fixture::new();
    let lock = File::create(fixture.0.join("management.lock")).unwrap();
    lock.try_lock().unwrap();
    assert_eq!(
        fixture.json(&["status", "--json"]),
        json!({"state": "busy"})
    );
    drop(lock);

    fs::write(fixture.0.join("profile"), "a\n").unwrap();
    let socket = UnixListener::bind(fixture.0.join("mgmt.sock")).unwrap();
    let server = std::thread::spawn(move || {
        for state in ["RECONNECTING,tls-error", "CONNECTED,SUCCESS"] {
            let (mut client, _) = socket.accept().unwrap();
            let mut request = String::new();
            let mut reader = BufReader::new(client.try_clone().unwrap());
            reader.read_line(&mut request).unwrap();
            assert_eq!(request, "state\n");
            write!(client, "1700000000,{state},10.8.0.6,192.0.2.1\nEND\n").unwrap();
            // Like OpenVPN, keep the management connection open until the client leaves.
            assert_eq!(reader.read_line(&mut request).unwrap(), 0);
        }
    });
    assert_eq!(
        fixture.json(&["status", "--json"])["state"],
        "transitioning"
    );
    assert_eq!(
        fixture.json(&["status", "--json"]),
        json!({
            "state": "connected", "detail": "CONNECTED", "profile": "a", "vpn_ip": "10.8.0.6"
        })
    );
    server.join().unwrap();
}
