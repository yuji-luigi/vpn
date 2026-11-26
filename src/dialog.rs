//! Native macOS dialogs for `vpn up --gui`. Secrets from dialogs are read over
//! a private stdout pipe, never passed as process arguments or printed.
use crate::util::*;
use std::process::{Command, Stdio};

fn run(script: &str, args: &[&str]) -> Res<String> {
    let out = Command::new("/usr/bin/osascript")
        .args(["-e", script, "--"])
        .args(args)
        .stdin(Stdio::null())
        .output()
        .ctx("opening macOS VPN dialog")?;
    if !out.status.success() {
        return Err(if String::from_utf8_lossy(&out.stderr).contains("(-128)") {
            "cancelled".into()
        } else {
            "macOS VPN dialog or authorization failed".into()
        });
    }
    let mut text = String::from_utf8(out.stdout).map_err(|_| "invalid dialog response")?;
    if text.ends_with('\n') {
        text.pop();
    }
    Ok(text)
}

pub fn input(message: &str, hidden: bool) -> Res<String> {
    run(
        r#"on run argv
            activate
            if item 2 of argv is "hidden" then
                set reply to display dialog (item 1 of argv) with title "VPN" default answer "" with hidden answer
            else
                set reply to display dialog (item 1 of argv) with title "VPN" default answer ""
            end if
            return text returned of reply
        end run"#,
        &[message, if hidden { "hidden" } else { "visible" }],
    )
}

pub fn save_password() -> Res<bool> {
    run(
        r#"on run
            activate
            set reply to display dialog "Save your VPN password in the macOS Keychain? Your one-time code is never saved." with title "VPN" buttons {"Don't Save", "Save"} default button "Don't Save"
            return button returned of reply
        end run"#,
        &[],
    ).map(|button| button == "Save")
}

pub fn start_openvpn(binary: &str, args: &[String]) -> Res<()> {
    let args: Vec<&str> = std::iter::once(binary)
        .chain(args.iter().map(String::as_str))
        .collect();
    run(
        r#"on run argv
            set cmd to "exec"
            repeat with arg in argv
                set cmd to cmd & " " & quoted form of (contents of arg)
            end repeat
            do shell script cmd with administrator privileges
        end run"#,
        &args,
    )
    .map(|_| ())
}
