//! Small helpers: errors, paths, prompts, dates, base64.
use std::fmt::Display;
use std::io::{self, Write};
use std::os::unix::fs::DirBuilderExt;
use std::path::PathBuf;
use std::process::Command;

pub type Res<T> = Result<T, String>;

/// Add context to any error: `fs::read(p).ctx("reading x")?`.
pub trait Ctx<T> {
    fn ctx(self, what: &str) -> Res<T>;
}
impl<T, E: Display> Ctx<T> for Result<T, E> {
    fn ctx(self, what: &str) -> Res<T> {
        self.map_err(|e| format!("{what}: {e}"))
    }
}

pub fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/".into()))
}
fn env_dir(var: &str, default: PathBuf) -> PathBuf {
    match std::env::var(var) {
        Ok(v) if !v.is_empty() => PathBuf::from(v),
        _ => default,
    }
}
pub fn vpn_dir() -> PathBuf {
    env_dir("VPN_PROFILES_DIR", home().join("vpn"))
}
pub fn config_dir() -> PathBuf {
    env_dir("VPN_CONFIG_DIR", home().join(".config/vpn"))
}
pub fn state_dir() -> PathBuf {
    env_dir("VPN_STATE_DIR", home().join(".local/state/vpn"))
}

/// Create a directory (and parents) with mode 700; tighten the final one if it exists.
pub fn ensure_dir_700(p: &std::path::Path) -> Res<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(p).ctx(&format!("creating {}", p.display()))?;
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o700)).ctx("chmod 700")
}

pub fn current_user() -> Res<String> {
    let out = Command::new("id").arg("-un").output().ctx("running id")?;
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if s.is_empty() { Err("cannot determine the current user".into()) } else { Ok(s) }
}

pub fn date_fmt(fmt: &str) -> String {
    Command::new("date")
        .arg(format!("+{fmt}"))
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

pub fn prompt(label: &str) -> Res<String> {
    eprint!("{label}");
    io::stderr().flush().ok();
    let mut s = String::new();
    let n = io::stdin().read_line(&mut s).ctx("reading input")?;
    if n == 0 {
        return Err("no input (stdin closed)".into());
    }
    Ok(s.trim().to_string())
}

/// `[Y/n]` style question.
pub fn confirm(label: &str, default_yes: bool) -> Res<bool> {
    let hint = if default_yes { "[Y/n]" } else { "[y/N]" };
    let a = prompt(&format!("{label} {hint} "))?.to_lowercase();
    Ok(match a.as_str() {
        "" => default_yes,
        "y" | "yes" => true,
        _ => false,
    })
}

pub fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if c.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn base64_vectors() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"bar"), "YmFy");
        assert_eq!(base64(b"8675309"), "ODY3NTMwOQ==");
    }
}
