//! config.json, targets.json, Keychain, state files.
use crate::util::*;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::net::Ipv4Addr;
use std::path::PathBuf;

#[derive(Serialize, Deserialize, Default, Clone, Debug, PartialEq)]
pub struct Target {
    pub name: String,
    pub ip: String,
    #[serde(default)]
    pub description: String,
}
#[derive(Serialize, Deserialize, Default)]
pub struct Targets {
    #[serde(default)]
    pub targets: Vec<Target>,
}

fn targets_path() -> PathBuf {
    config_dir().join("targets.json")
}
pub fn config_path() -> PathBuf {
    config_dir().join("config.json")
}

fn read_json<T: for<'a> Deserialize<'a> + Default>(p: &std::path::Path) -> Res<T> {
    match std::fs::read_to_string(p) {
        Ok(s) if s.trim().is_empty() => Ok(T::default()),
        Ok(s) => serde_json::from_str(&s).map_err(|e| format!("{}: {e}", p.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
        Err(e) => Err(format!("{}: {e}", p.display())),
    }
}
fn write_json<T: Serialize>(p: &std::path::Path, v: &T) -> Res<()> {
    ensure_dir_700(&config_dir())?;
    let mut s = serde_json::to_string_pretty(v).ctx("serializing")?;
    s.push('\n');
    crate::profile::write_atomic(p, s.as_bytes())
}

impl Targets {
    pub fn load() -> Res<Targets> {
        read_json(&targets_path())
    }
    pub fn save(&self) -> Res<()> {
        write_json(&targets_path(), self)
    }
    pub fn by_name(&self, n: &str) -> Option<&Target> {
        self.targets.iter().find(|t| t.name == n)
    }
    pub fn by_ip(&self, ip: Ipv4Addr) -> Option<&Target> {
        self.targets.iter().find(|t| t.ip.parse::<Ipv4Addr>().ok() == Some(ip))
    }
}

/// Target names also appear in `# name: ...` comments, so keep them boring.
pub fn valid_target_name(s: &str) -> bool {
    !s.is_empty() && s.len() <= 64 && s.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
}
pub fn valid_desc(s: &str) -> Res<()> {
    if s.contains(['\n', '\r']) { Err("description must be one line".into()) } else { Ok(()) }
}

#[derive(Serialize, Deserialize, Default)]
pub struct ProfileCfg {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}
#[derive(Serialize, Deserialize, Default)]
pub struct Config {
    #[serde(default)]
    pub profiles: BTreeMap<String, ProfileCfg>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}
impl Config {
    pub fn load() -> Res<Config> {
        read_json(&config_path())
    }
    pub fn save(&self) -> Res<()> {
        write_json(&config_path(), self)
    }
    pub fn username(&self, profile: &str) -> Option<String> {
        self.profiles.get(profile).and_then(|p| p.username.clone()).filter(|u| !u.is_empty())
    }
    pub fn set_username(&mut self, profile: &str, user: &str) {
        self.profiles.entry(profile.to_string()).or_default().username = Some(user.to_string());
    }
}

// ---- Keychain: generic password, service "vpn", account "<profile>:<username>" ----
const SERVICE: &str = "vpn";
pub fn keychain_account(profile: &str, user: &str) -> String {
    format!("{profile}:{user}")
}
/// errSecInteractionNotAllowed: the login keychain is locked and macOS can't show its unlock
/// dialog (SSH / mosh / herdr session). Fix: unlock it in the terminal and retry once.
const ERR_INTERACTION_NOT_ALLOWED: i32 = -25308;

fn unlock_keychain() -> bool {
    use std::io::IsTerminal;
    if !std::io::stdin().is_terminal() {
        return false;
    }
    eprintln!("the login Keychain is locked in this session (SSH/mosh): unlocking it, enter your Mac password");
    std::process::Command::new("/usr/bin/security")
        .arg("unlock-keychain")
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn with_unlock<T>(f: impl Fn() -> Result<T, security_framework::base::Error>) -> Result<T, security_framework::base::Error> {
    match f() {
        Err(e) if e.code() == ERR_INTERACTION_NOT_ALLOWED && unlock_keychain() => f(),
        r => r,
    }
}

pub fn keychain_get(account: &str) -> Option<String> {
    let b = with_unlock(|| security_framework::passwords::get_generic_password(SERVICE, account)).ok()?;
    String::from_utf8(b).ok()
}
pub fn keychain_set(account: &str, pw: &str) -> Res<()> {
    with_unlock(|| security_framework::passwords::set_generic_password(SERVICE, account, pw.as_bytes()))
        .map_err(|e| format!("saving to Keychain: {e}"))
}

// ---- state files (non-secret) ----
pub fn sock_path() -> PathBuf { state_dir().join("mgmt.sock") }
pub fn pid_path() -> PathBuf { state_dir().join("openvpn.pid") }
pub fn log_path() -> PathBuf { state_dir().join("openvpn.log") }
pub fn profile_file() -> PathBuf { state_dir().join("profile") }
pub fn applied_file() -> PathBuf { state_dir().join("applied-routes") }

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn names() {
        assert!(valid_target_name("dev-db"));
        assert!(!valid_target_name("a b"));
        assert!(!valid_target_name("a:b"));
        assert!(!valid_target_name(""));
    }
    #[test]
    fn config_keeps_unknown_fields() {
        let c: Config = serde_json::from_str(r#"{"profiles":{"p":{"username":"u","x":1}},"y":2}"#).unwrap();
        let s = serde_json::to_string(&c).unwrap();
        assert!(s.contains("\"x\":1") && s.contains("\"y\":2") && s.contains("\"username\":\"u\""));
        assert_eq!(c.username("p").as_deref(), Some("u"));
    }
}
