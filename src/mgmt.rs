//! OpenVPN management interface client (unix socket) plus protocol helpers.
use crate::util::*;
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

pub struct Mgmt {
    w: UnixStream,
    r: BufReader<UnixStream>,
    partial: Vec<u8>,
}

impl Mgmt {
    pub fn connect(path: &Path) -> std::io::Result<Mgmt> {
        let s = UnixStream::connect(path)?;
        let r = BufReader::new(s.try_clone()?);
        Ok(Mgmt { w: s, r, partial: vec![] })
    }

    /// Send one command line. Values are never logged.
    pub fn send(&mut self, line: &str) -> Res<()> {
        if line.contains(['\n', '\r', '\0']) {
            return Err("refusing to send a command containing a line break".into());
        }
        self.w.write_all(format!("{line}\n").as_bytes()).ctx("writing to management socket")
    }

    /// Next line, `Ok(None)` on timeout, Err on EOF (openvpn went away).
    pub fn read_line(&mut self, timeout: Duration) -> Res<Option<String>> {
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(None);
            }
            self.r.get_ref().set_read_timeout(Some(left)).ctx("socket timeout")?;
            match self.r.read_until(b'\n', &mut self.partial) {
                Ok(0) => return Err("management connection closed (openvpn exited?)".into()),
                Ok(_) if self.partial.ends_with(b"\n") => {
                    let s = String::from_utf8_lossy(&self.partial).trim_end_matches(['\r', '\n']).to_string();
                    self.partial.clear();
                    return Ok(Some(s));
                }
                Ok(_) => continue,
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => return Ok(None),
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) => return Err(format!("reading management socket: {e}")),
            }
        }
    }

    /// Run a command whose reply ends with `END` (e.g. `state`). Async `>` lines are skipped.
    pub fn command(&mut self, cmd: &str) -> Res<Vec<String>> {
        self.send(cmd)?;
        let mut out = vec![];
        loop {
            match self.read_line(Duration::from_secs(5))? {
                None => return Err(format!("no reply to '{cmd}'")),
                Some(l) if l == "END" => return Ok(out),
                Some(l) if l.starts_with("ERROR") => return Err(format!("openvpn: {l}")),
                Some(l) if l.starts_with('>') => {}
                Some(l) => out.push(l),
            }
        }
    }

    /// Run a one-line command (e.g. `signal SIGTERM`) and wait for its `SUCCESS:` / `ERROR:` reply.
    /// Closing the socket before that reply makes openvpn drop the command unread.
    pub fn command_ok(&mut self, cmd: &str) -> Res<String> {
        self.send(cmd)?;
        loop {
            match self.read_line(Duration::from_secs(5))? {
                None => return Err(format!("no reply to '{cmd}'")),
                Some(l) if l.starts_with("SUCCESS:") => return Ok(l),
                Some(l) if l.starts_with("ERROR") => return Err(format!("openvpn: {l}")),
                Some(_) => {} // >INFO banner, >STATE etc.
            }
        }
    }

    pub fn current_state(&mut self) -> Res<State> {
        let lines = self.command("state")?;
        lines.iter().rev().find_map(|l| parse_state(l)).ok_or_else(|| "no state in reply".into())
    }
}

/// `1700000000,CONNECTED,SUCCESS,10.8.0.6,198.51.100.10,1194,,` (with or without a `>STATE:` prefix)
#[derive(Debug, PartialEq, Clone)]
pub struct State {
    pub name: String,
    pub desc: String,
    pub local_ip: String,
    pub remote_ip: String,
}
pub fn parse_state(line: &str) -> Option<State> {
    let l = line.strip_prefix(">STATE:").unwrap_or(line);
    let f: Vec<&str> = l.split(',').collect();
    if f.len() < 3 || f[0].is_empty() || !f[0].bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let g = |i: usize| f.get(i).unwrap_or(&"").to_string();
    Some(State { name: g(1), desc: g(2), local_ip: g(3), remote_ip: g(4) })
}

/// What a `>PASSWORD:` line asks for.
#[derive(Debug, PartialEq)]
pub enum PasswordReq {
    /// `Need 'Auth' username/password`, optionally with a static challenge (flag, text)
    Auth { challenge: Option<(u32, String)> },
    /// `Verification Failed: 'Auth'`
    Failed(String),
    /// `Auth-Token:<token>`: the server's session token after a good login.
    /// Only a notice (openvpn keeps it itself), not a question. Never print it.
    Token,
    Other(String),
}
pub fn parse_password_line(rest: &str) -> PasswordReq {
    if rest.starts_with("Auth-Token:") {
        return PasswordReq::Token;
    }
    if rest.starts_with("Verification Failed") {
        return PasswordReq::Failed(rest.to_string());
    }
    if rest.starts_with("Need 'Auth' username/password") {
        let challenge = rest.find(" SC:").and_then(|p| {
            let sc = &rest[p + 4..];
            let (flag, text) = sc.split_once(',')?;
            Some((flag.trim().parse().ok()?, text.to_string()))
        });
        return PasswordReq::Auth { challenge };
    }
    PasswordReq::Other(rest.to_string())
}

/// Quote a value for the management protocol (backslash-escape `\` and `"`).
pub fn quote(s: &str) -> Res<String> {
    if s.contains(['\n', '\r', '\0']) {
        return Err("value contains a line break".into());
    }
    Ok(format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"")))
}

/// The password string for `password "Auth" ...`, per management-notes.txt (unquoted).
pub fn auth_secret(password: &str, otp: Option<&str>, flag: Option<u32>) -> String {
    match (otp, flag) {
        (Some(o), Some(f)) if f & 2 != 0 => format!("{password}{o}"),
        (Some(o), _) => format!("SCRV1:{}:{}", base64(password.as_bytes()), base64(o.as_bytes())),
        (None, _) => password.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn scrv1_matches_doc_example() {
        assert_eq!(auth_secret("bar", Some("8675309"), Some(1)), "SCRV1:YmFy:ODY3NTMwOQ==");
        assert_eq!(auth_secret("bar", Some("8675309"), Some(3)), "bar8675309");
        assert_eq!(auth_secret("bar", None, None), "bar");
    }
    #[test]
    fn quoting() {
        assert_eq!(quote(r#"a"b\c"#).unwrap(), r#""a\"b\\c""#);
        assert!(quote("a\nb").is_err());
        assert!(quote("a\rb").is_err());
    }
    #[test]
    fn password_lines() {
        assert_eq!(
            parse_password_line("Need 'Auth' username/password SC:1,Enter Authenticator Code"),
            PasswordReq::Auth { challenge: Some((1, "Enter Authenticator Code".into())) }
        );
        assert_eq!(
            parse_password_line("Need 'Auth' username/password UN:eXVqaQ== SC:3,Code, please"),
            PasswordReq::Auth { challenge: Some((3, "Code, please".into())) }
        );
        assert_eq!(parse_password_line("Need 'Auth' username/password"), PasswordReq::Auth { challenge: None });
        assert!(matches!(parse_password_line("Verification Failed: 'Auth'"), PasswordReq::Failed(_)));
        assert!(matches!(parse_password_line("Need 'Private Key' password"), PasswordReq::Other(_)));
    }
    #[test]
    fn state_lines() {
        let s = parse_state(">STATE:1700000000,CONNECTED,SUCCESS,10.8.0.6,198.51.100.10,1194,,").unwrap();
        assert_eq!((s.name.as_str(), s.desc.as_str(), s.local_ip.as_str(), s.remote_ip.as_str()), ("CONNECTED", "SUCCESS", "10.8.0.6", "198.51.100.10"));
        let w = parse_state("1700000001,WAIT,,,,,,").unwrap();
        assert_eq!(w.name, "WAIT");
        assert!(parse_state("SUCCESS: real-time state notification set to ON").is_none());
        assert!(parse_state("END").is_none());
    }
}

#[cfg(test)]
mod token_tests {
    use super::*;
    #[test]
    fn auth_token_is_a_notice() {
        assert!(matches!(parse_password_line("Auth-Token:SESS_ID_AT_abc+/="), PasswordReq::Token));
    }
}
