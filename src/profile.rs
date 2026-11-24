//! `.ovpn` profile handling. Only directive lines outside inline `<tag>` blocks are ever parsed
//! or printed; every other byte is preserved on rewrite.
use crate::util::*;
use std::net::Ipv4Addr;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::PathBuf;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Via,
    Bypass,
}
impl Kind {
    pub fn label(self) -> &'static str {
        match self { Kind::Via => "via VPN", Kind::Bypass => "bypass" }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Route {
    pub idx: usize,
    pub ip: Ipv4Addr,
    pub mask: String,
    pub kind: Kind,
    /// text of the `# ...` line directly above (without `#`, trailing `:` and `(added ...)`)
    pub comment: Option<String>,
}
impl Route {
    pub fn is_host(&self) -> bool {
        self.mask == "255.255.255.255"
    }
}

pub struct Profile {
    pub name: String,
    pub path: PathBuf,
    pub lines: Vec<String>,
}

pub fn valid_profile_name(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
}

/// Names of `~/vpn/<name>.ovpn` (exactly that suffix), sorted.
pub fn list_profiles() -> Res<Vec<String>> {
    let dir = vpn_dir();
    let rd = std::fs::read_dir(&dir).ctx(&format!("reading {}", dir.display()))?;
    let mut v: Vec<String> = rd
        .flatten()
        .filter_map(|e| e.file_name().to_str().map(String::from))
        .filter_map(|f| f.strip_suffix(".ovpn").map(String::from))
        .filter(|n| valid_profile_name(n))
        .collect();
    v.sort();
    Ok(v)
}

pub fn pick_name(arg: Option<String>, available: &[String]) -> Res<String> {
    match arg {
        Some(n) => {
            if !valid_profile_name(&n) {
                return Err(format!("invalid profile name '{n}' (allowed: A-Z a-z 0-9 . _ -)"));
            }
            if !available.contains(&n) {
                return Err(format!("no profile '{n}' (have: {})", available.join(", ")));
            }
            Ok(n)
        }
        None => match available.len() {
            0 => Err(format!("no .ovpn profiles in {}", vpn_dir().display())),
            1 => Ok(available[0].clone()),
            _ => Err(format!("several profiles, name one: {}", available.join(", "))),
        },
    }
}

impl Profile {
    pub fn load(arg: Option<String>) -> Res<Profile> {
        let name = pick_name(arg, &list_profiles()?)?;
        let path = vpn_dir().join(format!("{name}.ovpn"));
        let text = std::fs::read(&path).ctx(&format!("reading {}", path.display()))?;
        let text = String::from_utf8(text).map_err(|_| format!("{} is not valid UTF-8", path.display()))?;
        Ok(Profile { name, path, lines: split_lines(&text) })
    }

    /// Backup (mode 600) then atomic replace (mode 600). Returns the backup path.
    pub fn save(&self) -> Res<PathBuf> {
        let stamp = date_fmt("%Y%m%d-%H%M%S");
        let mut bname = self.path.as_os_str().to_owned();
        bname.push(format!(".bak-{stamp}"));
        let mut backup = PathBuf::from(&bname);
        let mut n = 2;
        while backup.exists() {
            // two saves in the same second must not overwrite the earlier backup
            let mut b = bname.clone();
            b.push(format!("-{n}"));
            backup = PathBuf::from(b);
            n += 1;
        }
        let old = std::fs::read(&self.path).ctx("reading profile for backup")?;
        write_atomic(&backup, &old)?;
        write_atomic(&self.path, self.lines.concat().as_bytes())?;
        Ok(backup)
    }
}

pub fn write_atomic(path: &std::path::Path, data: &[u8]) -> Res<()> {
    use std::io::Write;
    let dir = path.parent().ok_or("no parent dir")?;
    let tmp = dir.join(format!(".{}.tmp-{}", path.file_name().and_then(|s| s.to_str()).unwrap_or("f"), std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)
        .ctx(&format!("creating {}", tmp.display()))?;
    f.write_all(data).ctx("writing")?;
    f.sync_all().ctx("sync")?;
    drop(f);
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600)).ctx("chmod 600")?;
    std::fs::rename(&tmp, path).ctx(&format!("replacing {}", path.display()))
}

pub fn split_lines(text: &str) -> Vec<String> {
    text.split_inclusive('\n').map(String::from).collect()
}

fn trim_eol(s: &str) -> &str {
    s.trim_end_matches(['\n', '\r'])
}

/// Indexes of lines that are real directives (not inside an inline `<tag>...</tag>` block).
pub fn directive_indexes(lines: &[String]) -> Vec<usize> {
    let mut out = vec![];
    let mut open: Option<String> = None;
    for (i, l) in lines.iter().enumerate() {
        let t = trim_eol(l).trim();
        if let Some(tag) = &open {
            if t.strip_prefix("</").and_then(|r| r.strip_suffix('>')) == Some(tag.as_str()) {
                open = None;
            }
            continue;
        }
        if t.starts_with('<') && t.ends_with('>') && !t.starts_with("</") && t.len() > 2 {
            open = Some(t[1..t.len() - 1].to_string());
            continue;
        }
        out.push(i);
    }
    out
}

fn comment_text(line: &str) -> Option<String> {
    let t = trim_eol(line).trim_start();
    let t = t.strip_prefix('#')?.trim();
    let t = t.strip_suffix(':').unwrap_or(t);
    let t = match t.rfind(" (added ") {
        Some(p) if t.ends_with(')') => &t[..p],
        _ => t,
    };
    Some(t.trim().to_string())
}

pub fn routes(lines: &[String]) -> Vec<Route> {
    let mut out = vec![];
    for i in directive_indexes(lines) {
        let l = trim_eol(&lines[i]);
        if !l.starts_with("route ") {
            continue;
        }
        let t: Vec<&str> = l.split_whitespace().collect();
        let Some(ip) = t.get(1).and_then(|s| s.parse::<Ipv4Addr>().ok()) else { continue };
        let mask = t.get(2).copied().unwrap_or("255.255.255.255").to_string();
        let kind = if t.get(3) == Some(&"net_gateway") { Kind::Bypass } else { Kind::Via };
        let comment = if i > 0 { comment_text(&lines[i - 1]) } else { None };
        out.push(Route { idx: i, ip, mask, kind, comment });
    }
    out
}

/// Hostnames/IPs of `remote` lines.
pub fn remotes(lines: &[String]) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for i in directive_indexes(lines) {
        let t: Vec<&str> = trim_eol(&lines[i]).split_whitespace().collect();
        if t.len() >= 2 && t[0] == "remote" && !out.iter().any(|h| h == t[1]) {
            out.push(t[1].to_string());
        }
    }
    out
}

fn find_host_route(lines: &[String], ip: Ipv4Addr, kind: Kind) -> Option<Route> {
    routes(lines).into_iter().find(|r| r.ip == ip && r.kind == kind && r.is_host())
}

pub fn route_line(ip: Ipv4Addr, kind: Kind) -> String {
    match kind {
        Kind::Via => format!("route {ip} 255.255.255.255\n"),
        Kind::Bypass => format!("route {ip} 255.255.255.255 net_gateway\n"),
    }
}

pub fn comment_line(name: &str, desc: &str, date: &str) -> String {
    if desc.is_empty() {
        format!("# {name} (added {date}):\n")
    } else {
        format!("# {name}: {desc} (added {date}):\n")
    }
}

/// Insert comment + route after the last existing route line.
pub fn insert_route(lines: &mut Vec<String>, ip: Ipv4Addr, kind: Kind, comment: &str) -> Res<()> {
    let last = routes(lines).last().map(|r| r.idx).ok_or("no route line in the profile to insert after; add one by hand first")?;
    if !lines[last].ends_with('\n') {
        lines[last].push('\n');
    }
    lines.splice(last + 1..last + 1, [comment.to_string(), route_line(ip, kind)]);
    Ok(())
}

/// Remove a host route and its directly preceding `#` comment line. Returns whether found.
pub fn remove_route(lines: &mut Vec<String>, ip: Ipv4Addr, kind: Kind) -> bool {
    let Some(r) = find_host_route(lines, ip, kind) else { return false };
    let start = if r.idx > 0 && lines[r.idx - 1].trim_start().starts_with('#') { r.idx - 1 } else { r.idx };
    lines.drain(start..=r.idx);
    true
}

/// Replace a route's IP and (if given) its comment line, in place.
pub fn replace_route(lines: &mut [String], old: Ipv4Addr, kind: Kind, new_ip: Ipv4Addr, new_comment: Option<&str>) -> bool {
    let Some(r) = find_host_route(lines, old, kind) else { return false };
    lines[r.idx] = route_line(new_ip, kind);
    if let Some(c) = new_comment {
        if r.idx > 0 && lines[r.idx - 1].trim_start().starts_with('#') {
            lines[r.idx - 1] = c.to_string();
        }
    }
    true
}

/// The `(added DATE)` date from a comment line, if any.
pub fn added_date(lines: &[String], r: &Route) -> Option<String> {
    let c = lines.get(r.idx.checked_sub(1)?)?;
    let t = trim_eol(c);
    let p = t.rfind("(added ")?;
    Some(t[p + 7..].split(')').next()?.to_string())
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn fake() -> String {
        "client\ndev tun\nremote vpn.example.invalid 1194 udp\nstatic-challenge \"Enter Code\" 1\n\
# alpha: first (added 2026-01-01):\nroute 203.0.113.1 255.255.255.255\nroute 203.0.113.2 255.255.255.255 net_gateway\n\
\n<ca>\nFAKE\nroute 1.2.3.4 255.255.255.255\n</ca>\n<key>\nFAKEKEY\n</key>\n".to_string()
    }

    #[test]
    fn parse() {
        let l = split_lines(&fake());
        let r = routes(&l);
        assert_eq!(r.len(), 2, "route inside <ca> must be ignored");
        assert_eq!(r[0].kind, Kind::Via);
        assert_eq!(r[0].comment.as_deref(), Some("alpha: first"));
        assert_eq!(r[1].kind, Kind::Bypass);
        assert_eq!(remotes(&l), vec!["vpn.example.invalid"]);
    }

    #[test]
    fn insert_preserves_everything_else() {
        let orig = fake();
        let mut l = split_lines(&orig);
        let c = comment_line("beta", "second", "2026-02-02");
        insert_route(&mut l, "203.0.113.9".parse().unwrap(), Kind::Via, &c).unwrap();
        let new = l.concat();
        let expect = orig.replacen(
            "route 203.0.113.2 255.255.255.255 net_gateway\n",
            "route 203.0.113.2 255.255.255.255 net_gateway\n# beta: second (added 2026-02-02):\nroute 203.0.113.9 255.255.255.255\n",
            1,
        );
        assert_eq!(new, expect);
        assert!(new.contains("<ca>\nFAKE\nroute 1.2.3.4 255.255.255.255\n</ca>\n<key>\nFAKEKEY\n</key>\n"));
    }

    #[test]
    fn remove_takes_comment_only() {
        let orig = fake();
        let mut l = split_lines(&orig);
        assert!(remove_route(&mut l, "203.0.113.1".parse().unwrap(), Kind::Via));
        assert_eq!(l.concat(), orig.replacen("# alpha: first (added 2026-01-01):\nroute 203.0.113.1 255.255.255.255\n", "", 1));
        // second has no comment: previous line is a route, kept
        assert!(remove_route(&mut l, "203.0.113.2".parse().unwrap(), Kind::Bypass));
        assert!(!remove_route(&mut l, "1.2.3.4".parse().unwrap(), Kind::Via), "inline block line is not a route");
        assert!(l.concat().contains("<ca>\nFAKE\nroute 1.2.3.4"));
    }

    #[test]
    fn replace_in_place() {
        let mut l = split_lines(&fake());
        assert!(replace_route(&mut l, "203.0.113.1".parse().unwrap(), Kind::Via, "203.0.113.50".parse().unwrap(), Some("# new (added 2026-01-01):\n")));
        assert!(l.concat().contains("# new (added 2026-01-01):\nroute 203.0.113.50 255.255.255.255\n"));
    }

    #[test]
    fn names() {
        assert!(valid_profile_name("work-split.v2"));
        assert!(!valid_profile_name("a/b"));
        assert!(!valid_profile_name(""));
        assert!(!valid_profile_name("a b"));
        let av = vec!["a".to_string(), "b".to_string()];
        assert!(pick_name(None, &av).is_err());
        assert_eq!(pick_name(None, &av[..1]).unwrap(), "a");
        assert!(pick_name(Some("../x".into()), &av).is_err());
    }
}
