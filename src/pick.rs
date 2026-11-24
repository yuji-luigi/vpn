//! `vpn pick`: checkbox list of every known server; checked = a route line in the profile.
use crate::net;
use crate::profile::{self, Kind, Profile};
use crate::store::Targets;
use crate::util::*;
use crossterm::{
    cursor, event::{self, Event, KeyCode, KeyEventKind, KeyModifiers}, execute, queue,
    style::{Attribute, Print, SetAttribute}, terminal,
};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{stdout, Write};
use std::net::Ipv4Addr;

pub struct Item {
    pub ip: Ipv4Addr,
    pub label: String,
    pub desc: String,
    pub note: String,
    pub was: bool,
    pub on: bool,
}

pub struct SshHost {
    pub name: String,
    pub ip: Option<Ipv4Addr>,
    pub note: String,
}

/// The kind of route this profile is "about": bypass for a full tunnel, via VPN for a split tunnel.
pub fn profile_kind(lines: &[String]) -> Kind {
    let r = profile::routes(lines);
    let by = r.iter().filter(|r| r.kind == Kind::Bypass).count();
    if by > r.len() - by { Kind::Bypass } else { Kind::Via }
}

fn excluded_name(n: &str) -> bool {
    let l = n.to_lowercase();
    ["home-mac", "travel", "macbook", "github", "bitbucket"].iter().any(|x| l.contains(x))
}

/// Host names from ~/.ssh/config (plain `Host` lines, no wildcards), resolved with `ssh -G` (read-only).
pub fn ssh_hosts() -> Vec<SshHost> {
    let Ok(text) = std::fs::read_to_string(home().join(".ssh/config")) else { return vec![] };
    let mut names: Vec<String> = vec![];
    for l in text.lines() {
        let p: Vec<&str> = l.split_whitespace().collect();
        if p.first().map(|s| s.eq_ignore_ascii_case("host")) == Some(true) {
            names.extend(p[1..].iter().filter(|n| !n.contains(['*', '?', '!'])).map(|s| s.to_string()));
        }
    }
    let resolve = |name: &String| -> SshHost {
        let out = std::process::Command::new("ssh").args(["-G", name]).output();
        let out = out.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
        let host = out.lines().find_map(|l| l.strip_prefix("hostname ")).map(|s| s.trim().to_string()).unwrap_or(name.clone());
        if let Ok(ip) = host.parse::<Ipv4Addr>() {
            return SshHost { name: name.clone(), ip: Some(ip), note: String::new() };
        }
        let ips = net::resolve_v4(&host);
        match ips.len() {
            0 => SshHost { name: name.clone(), ip: None, note: "no DNS".into() },
            1 => SshHost { name: name.clone(), ip: Some(ips[0]), note: format!("DNS {host}") },
            _ => SshHost { name: name.clone(), ip: None, note: "several IPs".into() },
        }
    };
    let mut res = vec![];
    for chunk in names.chunks(16) {
        std::thread::scope(|s| {
            let hs: Vec<_> = chunk.iter().map(|n| s.spawn(move || resolve(n))).collect();
            res.extend(hs.into_iter().filter_map(|h| h.join().ok()));
        });
    }
    res
}

pub fn build_items(lines: &[String], kind: Kind, targets: &Targets, ssh: &[SshHost], servers: &BTreeSet<Ipv4Addr>) -> Vec<Item> {
    #[derive(Default)]
    struct Acc { names: Vec<String>, desc: String, note: String }
    let mut by_ip: BTreeMap<Ipv4Addr, Acc> = BTreeMap::new();
    for t in &targets.targets {
        if let Ok(ip) = t.ip.parse::<Ipv4Addr>() {
            let a = by_ip.entry(ip).or_default();
            a.names.push(t.name.clone());
            a.desc = t.description.clone();
        }
    }
    for h in ssh {
        let Some(ip) = h.ip else { continue };
        if excluded_name(&h.name) || servers.contains(&ip) || net::forbidden_reason(ip).is_some() {
            continue;
        }
        let a = by_ip.entry(ip).or_default();
        if !a.names.contains(&h.name) {
            a.names.push(h.name.clone());
        }
        if a.note.is_empty() {
            a.note = h.note.clone();
        }
    }
    let routed: Vec<_> = profile::routes(lines).into_iter().filter(|r| r.kind == kind && r.is_host()).collect();
    for r in &routed {
        let a = by_ip.entry(r.ip).or_default();
        if a.names.is_empty() {
            match r.comment.as_deref() {
                Some(c) => match c.split_once(": ") {
                    Some((n, d)) if crate::store::valid_target_name(n) => {
                        a.names.push(n.to_string());
                        a.desc = d.to_string();
                    }
                    _ => a.note = c.to_string(),
                },
                None => a.note = "profile only".into(),
            }
        }
    }
    let mut items: Vec<Item> = by_ip
        .into_iter()
        .map(|(ip, a)| {
            let was = routed.iter().any(|r| r.ip == ip);
            let note = if !a.desc.is_empty() { a.desc.clone() } else { a.note.clone() };
            let label = if a.names.is_empty() { "(no name)".to_string() } else { a.names.join(", ") };
            Item { ip, label, desc: a.desc, note, was, on: was }
        })
        .collect();
    items.sort_by_key(|i| (!i.was, if i.label == "(no name)" { "~".to_string() } else { i.label.to_lowercase() }));
    items
}

pub fn print_list(items: &[Item]) {
    for it in items {
        println!("{} {:<36} {:<16} {}", if it.on { "[x]" } else { "[ ]" }, it.label, it.ip, it.note);
    }
}

struct TermGuard;
impl TermGuard {
    fn enter() -> Res<TermGuard> {
        terminal::enable_raw_mode().ctx("raw mode")?;
        execute!(stdout(), terminal::EnterAlternateScreen, cursor::Hide).ctx("terminal")?;
        Ok(TermGuard)
    }
}
fn restore() {
    let _ = execute!(stdout(), cursor::Show, terminal::LeaveAlternateScreen);
    let _ = terminal::disable_raw_mode();
}
impl Drop for TermGuard {
    fn drop(&mut self) {
        restore();
    }
}

/// Returns true to save, false to quit without changes.
fn picker(items: &mut [Item], title: &str) -> Res<bool> {
    // the release profile aborts on panic, so Drop would not run: restore from a hook too
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |i| {
        restore();
        prev(i);
    }));
    let _g = TermGuard::enter()?;
    let (mut pos, mut top) = (0usize, 0usize);
    loop {
        let (w, h) = terminal::size().ctx("terminal size")?;
        let body = (h as usize).saturating_sub(3).max(1);
        top = top.min(pos).max((pos + 1).saturating_sub(body));
        let mut out = stdout();
        queue!(out, terminal::Clear(terminal::ClearType::All), cursor::MoveTo(0, 0),
            SetAttribute(Attribute::Bold), Print(trunc(&format!("{title}  space: toggle  enter: save  q: quit"), w)), SetAttribute(Attribute::Reset)).ctx("draw")?;
        for (row, it) in items.iter().enumerate().skip(top).take(body) {
            let mark = if it.on { "[x]" } else { "[ ]" };
            let change = if it.on && !it.was { "  +add" } else if it.was && !it.on { "  -remove" } else { "" };
            let text = format!("{mark} {:<34.34} {:<16} {:.30}{change}", it.label, it.ip, it.note);
            queue!(out, cursor::MoveTo(0, (row - top + 1) as u16)).ctx("draw")?;
            if row == pos { queue!(out, SetAttribute(Attribute::Reverse)).ctx("draw")?; }
            queue!(out, Print(trunc(&text, w)), SetAttribute(Attribute::Reset)).ctx("draw")?;
        }
        let add = items.iter().filter(|i| i.on && !i.was).count();
        let del = items.iter().filter(|i| i.was && !i.on).count();
        let on = items.iter().filter(|i| i.on).count();
        queue!(out, cursor::MoveTo(0, h.saturating_sub(1)), Print(trunc(&format!("{on} routed  |  +{add} -{del} pending"), w))).ctx("draw")?;
        out.flush().ctx("draw")?;
        let Event::Key(k) = event::read().ctx("input")? else { continue };
        if k.kind != KeyEventKind::Press { continue; }
        let last = items.len().saturating_sub(1);
        match k.code {
            KeyCode::Down | KeyCode::Char('j') => pos = (pos + 1).min(last),
            KeyCode::Up | KeyCode::Char('k') => pos = pos.saturating_sub(1),
            KeyCode::Char(' ') if !items.is_empty() => {
                items[pos].on = !items[pos].on;
                pos = (pos + 1).min(last);
            }
            KeyCode::Enter => return Ok(true),
            KeyCode::Char('q') | KeyCode::Esc => return Ok(false),
            KeyCode::Char('c') if k.modifiers.contains(KeyModifiers::CONTROL) => return Ok(false),
            _ => {}
        }
    }
}

/// Arrow-key single choice. Returns the chosen index, or None on q/Esc/Ctrl-C.
pub fn choose_one(title: &str, rows: &[String]) -> Res<Option<usize>> {
    if rows.is_empty() {
        return Ok(None);
    }
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |i| {
        restore();
        prev(i);
    }));
    let _g = TermGuard::enter()?;
    let (mut pos, mut top) = (0usize, 0usize);
    loop {
        let (w, h) = terminal::size().ctx("terminal size")?;
        let body = (h as usize).saturating_sub(2).max(1);
        top = top.min(pos).max((pos + 1).saturating_sub(body));
        let mut out = stdout();
        queue!(out, terminal::Clear(terminal::ClearType::All), cursor::MoveTo(0, 0),
            SetAttribute(Attribute::Bold), Print(trunc(&format!("{title}  ↑/↓: move  enter: select  q: cancel"), w)),
            SetAttribute(Attribute::Reset)).ctx("draw")?;
        for (row, text) in rows.iter().enumerate().skip(top).take(body) {
            queue!(out, cursor::MoveTo(0, (row - top + 1) as u16)).ctx("draw")?;
            let line = format!("{} {text}", if row == pos { ">" } else { " " });
            if row == pos { queue!(out, SetAttribute(Attribute::Reverse)).ctx("draw")?; }
            queue!(out, Print(trunc(&line, w)), SetAttribute(Attribute::Reset)).ctx("draw")?;
        }
        out.flush().ctx("draw")?;
        let Event::Key(k) = event::read().ctx("input")? else { continue };
        if k.kind != KeyEventKind::Press { continue; }
        let last = rows.len() - 1;
        match k.code {
            KeyCode::Down | KeyCode::Char('j') => pos = (pos + 1).min(last),
            KeyCode::Up | KeyCode::Char('k') => pos = pos.saturating_sub(1),
            KeyCode::Enter => return Ok(Some(pos)),
            KeyCode::Char('q') | KeyCode::Esc => return Ok(None),
            KeyCode::Char('c') if k.modifiers.contains(KeyModifiers::CONTROL) => return Ok(None),
            _ => {}
        }
    }
}

fn trunc(s: &str, w: u16) -> String {
    s.chars().take((w as usize).saturating_sub(1)).collect()
}

/// Apply the changes to the profile lines. Returns (added, removed) items.
pub fn apply(lines: &mut Vec<String>, items: &[Item], kind: Kind, date: &str) -> Res<(Vec<Ipv4Addr>, Vec<Ipv4Addr>)> {
    let (mut added, mut removed) = (vec![], vec![]);
    for it in items.iter().filter(|i| i.was && !i.on) {
        if profile::remove_route(lines, it.ip, kind) { removed.push(it.ip); }
    }
    for it in items.iter().filter(|i| i.on && !i.was) {
        let name = it.label.split(", ").next().unwrap_or(&it.label);
        let c = profile::comment_line(name, &it.desc, date);
        profile::insert_route(lines, it.ip, kind, &c)?;
        added.push(it.ip);
    }
    Ok((added, removed))
}

pub fn run(profile_arg: Option<String>, list: bool) -> Res<()> {
    let mut p = Profile::load(profile_arg)?;
    let kind = profile_kind(&p.lines);
    let targets = Targets::load()?;
    let servers = net::server_ips(&profile::remotes(&p.lines));
    let mut items = build_items(&p.lines, kind, &targets, &ssh_hosts(), &servers);
    if list {
        print_list(&items);
        return Ok(());
    }
    if items.is_empty() {
        return Err("nothing to pick (no targets, ssh hosts or routes)".into());
    }
    let title = format!("VPN routes: {} ({})", p.name, kind.label());
    if !picker(&mut items, &title)? || items.iter().all(|i| i.on == i.was) {
        println!("no changes");
        return Ok(());
    }
    for it in items.iter().filter(|i| i.on && !i.was) {
        net::validate_target(it.ip, &servers)?;
    }
    let (added, removed) = apply(&mut p.lines, &items, kind, &date_fmt("%Y-%m-%d"))?;
    let backup = p.save()?;
    for ip in &added { println!("+ {ip}"); }
    for ip in &removed { println!("- {ip}"); }
    println!("backup: {}", backup.display());
    println!("If connected: `vpn reload` applies this live.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Target;

    #[test]
    fn merge_and_apply() {
        let mut lines = profile::split_lines(&profile::tests::fake());
        let kind = Kind::Via;
        let targets = Targets { targets: vec![Target { name: "tgt".into(), ip: "203.0.113.7".into(), description: "d".into() }] };
        let ssh = vec![
            SshHost { name: "web".into(), ip: Some("203.0.113.8".parse().unwrap()), note: "".into() },
            SshHost { name: "github-x".into(), ip: Some("203.0.113.9".parse().unwrap()), note: "".into() },
            SshHost { name: "lan".into(), ip: Some("192.168.1.2".parse().unwrap()), note: "".into() },
            SshHost { name: "srv".into(), ip: Some("203.0.113.66".parse().unwrap()), note: "".into() },
        ];
        let servers: BTreeSet<Ipv4Addr> = ["203.0.113.66".parse().unwrap()].into();
        let mut items = build_items(&lines, kind, &targets, &ssh, &servers);
        let names: Vec<_> = items.iter().map(|i| (i.label.as_str(), i.on)).collect();
        assert_eq!(names, vec![("alpha", true), ("tgt", false), ("web", false)]);
        items[0].on = false;
        items[1].on = true;
        let (a, r) = apply(&mut lines, &items, kind, "2026-03-03").unwrap();
        assert_eq!((a.len(), r.len()), (1, 1));
        let s = lines.concat();
        assert!(s.contains("# tgt: d (added 2026-03-03):\nroute 203.0.113.7 255.255.255.255\n"));
        assert!(!s.contains("alpha"));
        assert!(s.contains("<ca>\nFAKE\nroute 1.2.3.4 255.255.255.255\n</ca>"));
    }
}
