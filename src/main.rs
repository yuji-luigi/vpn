mod dialog;
mod gui_install;
mod mgmt;
mod net;
mod pick;
mod profile;
mod store;
mod util;

use clap::{Parser, Subcommand};
use mgmt::{Mgmt, PasswordReq};
use profile::{Kind, Profile};
use std::collections::BTreeMap;
use std::os::unix::fs::OpenOptionsExt;
use std::net::Ipv4Addr;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use store::*;
use util::*;

#[derive(Parser)]
#[command(name = "vpn", version, about = "Small OpenVPN CLI: connect, status, and manage the route list of a profile")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Connect (asks for admin authorization, the VPN password and the OTP)
    Up {
        profile: Option<String>,
        /// Use macOS dialogs instead of terminal prompts
        #[arg(long, requires = "profile")]
        gui: bool,
    },
    /// Disconnect (no root needed)
    Down,
    /// Show state, profile, utun device and VPN IP
    Status { #[arg(long)] json: bool },
    /// List available VPN profile names as JSON
    Profiles,
    /// Manage the macOS menu bar companion
    Gui { #[command(subcommand)] cmd: GuiCmd },
    /// List the route lines of a profile (via VPN or bypass)
    Routes { profile: Option<String> },
    /// Add a target (and its route line)
    Add {
        #[arg(long)] ip: Option<String>,
        #[arg(long)] name: Option<String>,
        #[arg(long)] desc: Option<String>,
        /// route bypasses the VPN (net_gateway) instead of going through it
        #[arg(long)] bypass: bool,
        /// only save in targets.json, no route line
        #[arg(long)] no_route: bool,
        #[arg(long)] profile: Option<String>,
    },
    /// Change a target's name, IP or description
    Edit {
        name: String,
        #[arg(long)] ip: Option<String>,
        #[arg(long)] rename: Option<String>,
        #[arg(long)] desc: Option<String>,
        #[arg(long)] profile: Option<String>,
    },
    /// Remove a target and its route line
    Forget { name: String, #[arg(long)] profile: Option<String> },
    /// Checkbox picker for the route list
    Pick {
        profile: Option<String>,
        /// print the list only
        #[arg(long)] list: bool,
    },
    /// Which interface does this IP use right now?
    Check { ip: String },
    /// Apply the profile's route lines to the running connection (uses sudo)
    Reload,
}

#[derive(Subcommand)]
enum GuiCmd {
    /// Download and install VPN Menu in ~/Applications
    Install {
        /// Install from a trusted local release ZIP instead of downloading
        #[arg(long)]
        archive: Option<std::path::PathBuf>,
    },
}

fn main() {
    let cli = Cli::parse();
    let r = match cli.cmd {
        Cmd::Up { profile, gui } => with_management_lock(|| cmd_up(profile, gui)),
        Cmd::Down => with_management_lock(cmd_down),
        Cmd::Status { json } => cmd_status(json),
        Cmd::Profiles => print_json(&profile::list_profiles),
        Cmd::Gui { cmd: GuiCmd::Install { archive } } => gui_install::install(archive),
        Cmd::Routes { profile } => cmd_routes(profile),
        Cmd::Add { ip, name, desc, bypass, no_route, profile } => cmd_add(ip, name, desc, bypass, no_route, profile),
        Cmd::Edit { name, ip, rename, desc, profile } => cmd_edit(name, ip, rename, desc, profile),
        Cmd::Forget { name, profile } => cmd_forget(name, profile),
        Cmd::Pick { profile, list } => pick::run(profile, list),
        Cmd::Check { ip } => cmd_check(&ip),
        Cmd::Reload => with_management_lock(cmd_reload),
    };
    if let Err(e) = r {
        eprintln!("vpn: {e}");
        std::process::exit(1);
    }
}

// ---------- connection helpers ----------

// OpenVPN accepts only one management client. In particular, periodic status
// checks must not take that slot while `up` is waiting for credentials.
fn management_lock() -> Res<Option<std::fs::File>> {
    let dir = state_dir();
    ensure_dir_700(&dir)?;
    let file = std::fs::OpenOptions::new().read(true).write(true).create(true)
        .mode(0o600).open(dir.join("management.lock")).ctx("opening management lock")?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(e) => Err(format!("locking management: {e}")),
    }
}

fn with_management_lock(f: impl FnOnce() -> Res<()>) -> Res<()> {
    // Let a concurrent, quick status poll finish before reporting contention.
    let deadline = Instant::now() + Duration::from_millis(300);
    loop {
        if let Some(_lock) = management_lock()? { return f(); }
        if Instant::now() >= deadline { return Err("another VPN command is in progress; try again".into()); }
        std::thread::sleep(Duration::from_millis(30));
    }
}

fn print_json<T: serde::Serialize>(value: impl FnOnce() -> Res<T>) -> Res<()> {
    println!("{}", serde_json::to_string(&value()?).ctx("encoding JSON")?);
    Ok(())
}

/// `Ok(None)` = nothing listening (not running).
fn connect_mgmt() -> Res<Option<Mgmt>> {
    use std::io::ErrorKind::*;
    match Mgmt::connect(&sock_path()) {
        Ok(m) => Ok(Some(m)),
        Err(e) if matches!(e.kind(), NotFound | ConnectionRefused) => Ok(None),
        Err(e) if e.kind() == PermissionDenied => Err(format!(
            "cannot open {} (permission denied). openvpn probably created it root-only; fix once with: sudo chown {} {}",
            sock_path().display(), current_user().unwrap_or_default(), sock_path().display())),
        Err(e) => Err(format!("management socket: {e}")),
    }
}

fn saved_profile() -> String {
    std::fs::read_to_string(profile_file()).map(|s| s.trim().to_string()).unwrap_or_else(|_| "?".into())
}

fn openvpn_bin() -> Res<&'static str> {
    ["/opt/homebrew/sbin/openvpn", "/usr/local/sbin/openvpn"]
        .into_iter()
        .find(|p| std::path::Path::new(p).exists())
        .ok_or_else(|| "openvpn not found (brew install openvpn)".into())
}

fn kill_openvpn(m: &mut Mgmt) {
    let _ = m.command_ok("signal SIGTERM");
}

// ---------- up ----------

/// No profile named + interactive terminal: arrow-key list of ~/vpn/*.ovpn (name + server).
fn choose_profile() -> Res<Option<String>> {
    use std::io::IsTerminal;
    let names = profile::list_profiles()?;
    if names.is_empty() || !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        return Ok(None); // Profile::load gives the usual error / single default
    }
    let rows: Vec<String> = names.iter().map(|n| {
        let server = Profile::load(Some(n.clone()))
            .map(|p| profile::remotes(&p.lines).join(", "))
            .unwrap_or_default();
        format!("{n:<28} {server}")
    }).collect();
    match pick::choose_one("Connect which VPN profile?", &rows)? {
        Some(i) => Ok(Some(names[i].clone())),
        None => Err("cancelled".into()),
    }
}

fn cmd_up(arg: Option<String>, gui: bool) -> Res<()> {
    let arg = match arg {
        Some(a) => Some(a),
        None => choose_profile()?,
    };
    let p = Profile::load(arg)?;
    eprintln!("profile: {}", p.name);
    if connect_mgmt()?.is_some() {
        return Err(format!("already running (profile {}); run `vpn down` first", saved_profile()));
    }
    let sd = state_dir();
    ensure_dir_700(&sd)?;
    for f in [sock_path(), pid_path()] {
        let _ = std::fs::remove_file(f); // stale leftovers
    }
    let me = current_user()?;
    let sock = sock_path();
    let (log, pid) = (log_path(), pid_path());
    // fixed options come after --config so they override the profile
    let args: Vec<String> = [
        "--config", &p.path.to_string_lossy(),
        "--script-security", "1",
        "--daemon", "vpn",
        "--management", &sock.to_string_lossy(), "unix",
        "--management-client-user", &me,
        "--management-query-passwords",
        "--management-hold",
        "--auth-nocache",
        "--log", &log.to_string_lossy(),
        "--writepid", &pid.to_string_lossy(),
    ].iter().map(|s| s.to_string()).collect();
    // create the log as me first: openvpn (root) truncates it but keeps the owner, so I can read it
    let _ = std::fs::remove_file(&log);
    std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&log)
        .ctx(&format!("creating {}", log.display()))?;
    let binary = openvpn_bin()?;
    if gui {
        dialog::start_openvpn(binary, &args)
            .map_err(|e| if e == "cancelled" { e } else { format!("{e}; see {}", log.display()) })?;
    } else {
        eprintln!("starting openvpn with sudo (Mac password may be asked)...");
        let st = Command::new("sudo").arg(binary).args(&args).status().ctx("running sudo")?;
        if !st.success() {
            return Err(format!("openvpn did not start (exit {}); see {}", st.code().unwrap_or(-1), log.display()));
        }
    }
    let mut m = wait_for_socket(&sock, &log)?;
    let result = (|| {
        std::fs::write(profile_file(), format!("{}\n", p.name)).ctx("writing state")?;
        m.send("state on")?;
        m.send("hold release")?;
        handshake(&mut m, &p, gui)
    })();
    match result {
        Ok(state) => {
            save_applied(&p)?;
            print_status_from(&state, &p.name);
            Ok(())
        }
        Err(e) => {
            kill_openvpn(&mut m);
            Err(e)
        }
    }
}

fn wait_for_socket(sock: &std::path::Path, log: &std::path::Path) -> Res<Mgmt> {
    let end = Instant::now() + Duration::from_secs(15);
    loop {
        match Mgmt::connect(sock) {
            Ok(m) => return Ok(m),
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                return Err(format!("{} exists but is not accessible to you (root-only). Fix: sudo chown {} {} ; then `vpn down` / retry",
                    sock.display(), current_user().unwrap_or_default(), sock.display()));
            }
            Err(_) if Instant::now() < end => std::thread::sleep(Duration::from_millis(200)),
            Err(e) => return Err(format!("management socket never appeared ({e}); see {}", log.display())),
        }
    }
}

struct Creds { user: String, secret: String, save: Option<(String, String)> }

fn gather_creds(p: &Profile, challenge: &Option<(u32, String)>, gui: bool) -> Res<Creds> {
    let mut cfg = Config::load()?;
    let user = match cfg.username(&p.name) {
        Some(u) => u,
        None => {
            let label = format!("VPN login name for {} (the VPN account name, usually not your email): ", p.name);
            let u = if gui { dialog::input(&label, false)?.trim().to_string() } else { prompt(&label)? };
            if u.is_empty() { return Err("empty username".into()); }
            cfg.set_username(&p.name, &u);
            cfg.save()?;
            u
        }
    };
    let acct = keychain_account(&p.name, &user);
    let (password, save) = match keychain_get(&acct) {
        Some(pw) => {
            eprintln!("using the password from the Keychain ({acct})");
            (pw, None)
        }
        None => {
            let label = format!("VPN password for {user}: ");
            let pw = if gui { dialog::input(&label, true)? } else { rpassword::prompt_password(label).ctx("reading password")? };
            let save = if gui { dialog::save_password()? }
                else { confirm("Save this VPN password in the macOS Keychain (next time only the code is asked)?", false)? };
            let save = save.then(|| (acct.clone(), pw.clone()));
            (pw, save)
        }
    };
    let (otp, flag) = match challenge {
        Some((flag, text)) => {
            let label = format!("{text} (6 digits): ");
            let o = if gui { dialog::input(&label, flag & 1 == 0)? }
                else if flag & 1 != 0 { prompt(&label)? }
                else { rpassword::prompt_password(label).ctx("reading code")? };
            let o = o.trim().to_string();
            if o.len() != 6 || !o.bytes().all(|b| b.is_ascii_digit()) {
                return Err("the code must be 6 digits".into());
            }
            (Some(o), Some(*flag))
        }
        None => (None, None),
    };
    Ok(Creds { user, secret: mgmt::auth_secret(&password, otp.as_deref(), flag), save })
}

/// Drive the management dialog until CONNECTED.
fn handshake(m: &mut Mgmt, p: &Profile, gui: bool) -> Res<mgmt::State> {
    let mut deadline = Instant::now() + Duration::from_secs(30);
    let mut pending_save: Option<(String, String)> = None;
    let mut last = String::new();
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let Some(line) = m.read_line(left)? else {
            return Err(format!("timed out waiting for the VPN (last state: {last}); see {}", log_path().display()));
        };
        if let Some(rest) = line.strip_prefix(">PASSWORD:") {
            match mgmt::parse_password_line(rest) {
                PasswordReq::Auth { challenge } => {
                    let c = gather_creds(p, &challenge, gui)?;
                    m.send(&format!("username \"Auth\" {}", mgmt::quote(&c.user)?))?;
                    m.send(&format!("password \"Auth\" {}", mgmt::quote(&c.secret)?))?;
                    pending_save = c.save;
                    deadline = Instant::now() + Duration::from_secs(60);
                    eprintln!("credentials sent, waiting...");
                }
                PasswordReq::Token => eprintln!("login accepted (session token received)"),
                PasswordReq::Failed(_) => return Err(auth_failed_hint(p)),
                PasswordReq::Other(s) => return Err(format!("openvpn asks for something vpn cannot answer: {s}")),
            }
        } else if line.starts_with(">STATE:") {
            let Some(s) = mgmt::parse_state(&line) else { continue };
            match (s.name.as_str(), s.desc.as_str()) {
                ("CONNECTED", "SUCCESS") => {
                    if let Some((acct, pw)) = pending_save {
                        match keychain_set(&acct, &pw) {
                            Ok(()) => eprintln!("password saved in Keychain ({acct})"),
                            Err(e) => eprintln!("warning: {e}"),
                        }
                    }
                    return Ok(s);
                }
                ("AUTH_FAILED", _) => return Err(auth_failed_hint(p)),
                ("EXITING", d) => return Err(format!("openvpn is exiting ({d}); see {}", log_path().display())),
                (n, _) => {
                    if n != last { eprintln!("state: {n}"); }
                    last = n.to_string();
                }
            }
        } else if line.starts_with(">FATAL:") {
            return Err(format!("openvpn: {}", &line[7..]));
        } else if line.starts_with("ERROR") {
            eprintln!("openvpn: {line}");
        }
    }
}

fn auth_failed_hint(p: &Profile) -> String {
    let user = Config::load().ok().and_then(|c| c.username(&p.name)).unwrap_or_default();
    format!("AUTH_FAILED: wrong login name, password or code (login name used: '{user}'; change it in {}). \
If the saved Keychain password is stale: security delete-generic-password -s vpn -a '{}'. Log: {}",
        store::config_path().display(), keychain_account(&p.name, &user), log_path().display())
}

fn host_routes(p: &Profile) -> Vec<(Ipv4Addr, Kind)> {
    profile::routes(&p.lines).into_iter().filter(|r| r.is_host()).map(|r| (r.ip, r.kind)).collect()
}

fn read_applied() -> Option<BTreeMap<Ipv4Addr, Kind>> {
    let s = std::fs::read_to_string(applied_file()).ok()?;
    Some(s.lines().filter_map(|l| {
        let (k, ip) = l.split_once(' ')?;
        Some((ip.parse().ok()?, if k == "bypass" { Kind::Bypass } else { Kind::Via }))
    }).collect())
}
fn write_applied(m: &BTreeMap<Ipv4Addr, Kind>) -> Res<()> {
    let s: String = m.iter().map(|(ip, k)| format!("{} {ip}\n", if *k == Kind::Bypass { "bypass" } else { "via" })).collect();
    profile::write_atomic(&applied_file(), s.as_bytes())
}
fn save_applied(p: &Profile) -> Res<()> {
    write_applied(&host_routes(p).into_iter().collect())
}

// ---------- down / status ----------

fn cmd_down() -> Res<()> {
    let Some(mut m) = connect_mgmt()? else {
        println!("not running");
        return Ok(());
    };
    m.command_ok("signal SIGTERM")?;
    drop(m);
    eprintln!("disconnecting...");
    let end = Instant::now() + Duration::from_secs(20);
    while Instant::now() < end {
        if !pid_alive() && Mgmt::connect(&sock_path()).is_err() {
            println!("disconnected");
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    Err(format!("openvpn still running after 20s; see {}", log_path().display()))
}

fn pid_alive() -> bool {
    let Ok(s) = std::fs::read_to_string(pid_path()) else { return false };
    let pid = s.trim();
    !pid.is_empty() && pid.bytes().all(|b| b.is_ascii_digit())
        && Command::new("ps").args(["-p", pid, "-o", "pid="]).stdout(Stdio::null()).stderr(Stdio::null()).status().map(|s| s.success()).unwrap_or(false)
}

fn print_status_from(s: &mgmt::State, profile: &str) {
    println!("running");
    println!("  state:   {}{}", s.name, if s.desc.is_empty() { String::new() } else { format!(" ({})", s.desc) });
    println!("  profile: {profile}");
    if !s.local_ip.is_empty() {
        println!("  utun:    {}", net::find_utun(&s.local_ip).unwrap_or_else(|| "?".into()));
        println!("  vpn ip:  {}", s.local_ip);
    }
    if !s.remote_ip.is_empty() {
        println!("  server:  {}", s.remote_ip);
    }
}

fn cmd_status(json: bool) -> Res<()> {
    let busy = || {
        if json { print_json(|| Ok(serde_json::json!({"state": "busy"}))) }
        else { println!("busy: another VPN command is in progress; try again in a moment"); Ok(()) }
    };
    let Some(_lock) = management_lock()? else { return busy() };
    let Some(mut m) = connect_mgmt()? else {
        if json { return print_json(|| Ok(serde_json::json!({"state": "disconnected"}))); }
        println!("not running");
        return Ok(());
    };
    match m.current_state() {
        Ok(s) if json => print_json(|| Ok(serde_json::json!({
            "state": if s.name == "CONNECTED" && s.desc == "SUCCESS" { "connected" } else { "transitioning" },
            "detail": s.name, "profile": saved_profile(), "vpn_ip": s.local_ip,
        }))),
        Ok(s) => { print_status_from(&s, &saved_profile()); Ok(()) }
        Err(_) => busy(),
    }
}

// ---------- routes / check ----------

fn cmd_routes(arg: Option<String>) -> Res<()> {
    let p = Profile::load(arg)?;
    let targets = Targets::load()?;
    println!("profile {}", p.name);
    for r in profile::routes(&p.lines) {
        let name = targets.by_ip(r.ip).map(|t| t.name.clone()).or(r.comment.clone()).unwrap_or_default();
        let mask = if r.is_host() { String::new() } else { format!("/{}", r.mask) };
        println!("{:<8} {:<16}{} {}", r.kind.label(), r.ip, mask, name);
    }
    Ok(())
}

fn cmd_check(ip: &str) -> Res<()> {
    let ip = net::parse_ip(ip)?;
    let (iface, gw) = net::route_get(ip)?;
    let gw = gw.unwrap_or_else(|| "-".into());
    let vpn_utun = connect_mgmt().ok().flatten().and_then(|mut m| m.current_state().ok()).and_then(|s| net::find_utun(&s.local_ip));
    let verdict = match (&vpn_utun, iface.starts_with("utun")) {
        (Some(u), true) if *u == iface => "through the VPN".to_string(),
        (Some(_), true) => "another tunnel (not the VPN, e.g. Tailscale)".to_string(),
        (None, true) => "a tunnel (VPN not running; probably Tailscale)".to_string(),
        _ => "NOT through the VPN (direct)".to_string(),
    };
    println!("{ip}: interface {iface}, gateway {gw}: {verdict}");
    Ok(())
}

// ---------- add / edit / forget ----------

fn servers_of(p: &Profile) -> std::collections::BTreeSet<Ipv4Addr> {
    net::server_ips(&profile::remotes(&p.lines))
}

fn cmd_add(ip: Option<String>, name: Option<String>, desc: Option<String>, bypass: bool, no_route: bool, prof: Option<String>) -> Res<()> {
    let interactive = ip.is_none() && name.is_none();
    let ip = match ip { Some(v) => v, None => prompt("IP (required): ")? };
    let name = match name { Some(v) => v, None => prompt("name (required): ")? };
    let desc = match desc { Some(v) => v, None if interactive => prompt("description (optional): ")?, None => String::new() };
    let route_now = if no_route { false } else if interactive { confirm("route now?", true)? } else { true };
    let kind = if bypass { Kind::Bypass } else { Kind::Via };

    let ip = net::parse_ip(&ip)?;
    if !valid_target_name(&name) { return Err("name is required: letters, digits, . _ - (max 64)".into()); }
    valid_desc(&desc)?;
    let mut p = Profile::load(prof)?;
    net::validate_target(ip, &servers_of(&p))?;
    let mut targets = Targets::load()?;
    if targets.by_name(&name).is_some() { return Err(format!("name '{name}' already exists")); }
    if let Some(t) = targets.by_ip(ip) { return Err(format!("{ip} is already target '{}'", t.name)); }
    if route_now && profile::routes(&p.lines).iter().any(|r| r.ip == ip && r.is_host()) {
        return Err(format!("{ip} already has a route line in {}", p.name));
    }
    if route_now {
        let c = profile::comment_line(&name, &desc, &date_fmt("%Y-%m-%d"));
        profile::insert_route(&mut p.lines, ip, kind, &c)?;
    }
    targets.targets.push(Target { name: name.clone(), ip: ip.to_string(), description: desc });
    if route_now {
        let backup = p.save()?;
        println!("route added to {} ({}); backup {}", p.name, kind.label(), backup.display());
    }
    targets.save()?;
    println!("target '{name}' {ip} saved");
    if route_now { println!("If connected: `vpn reload` applies it live."); }
    Ok(())
}

fn comment_for(old_lines: &[String], r: &profile::Route, name: &str, desc: &str) -> String {
    let date = profile::added_date(old_lines, r).unwrap_or_else(|| date_fmt("%Y-%m-%d"));
    profile::comment_line(name, desc, &date)
}

fn cmd_edit(name: String, ip: Option<String>, rename: Option<String>, desc: Option<String>, prof: Option<String>) -> Res<()> {
    let mut targets = Targets::load()?;
    let cur = targets.by_name(&name).cloned().ok_or_else(|| format!("no target named '{name}'"))?;
    let interactive = ip.is_none() && rename.is_none() && desc.is_none();
    let (ip, new_name, desc) = if interactive {
        let ask = |l: &str, d: &str| -> Res<String> { let v = prompt(&format!("{l} [{d}]: "))?; Ok(if v.is_empty() { d.to_string() } else { v }) };
        (ask("IP", &cur.ip)?, ask("name", &cur.name)?, ask("description", &cur.description)?)
    } else {
        (ip.unwrap_or(cur.ip.clone()), rename.unwrap_or(cur.name.clone()), desc.unwrap_or(cur.description.clone()))
    };
    let new_ip = net::parse_ip(&ip)?;
    let old_ip = net::parse_ip(&cur.ip)?;
    if !valid_target_name(&new_name) { return Err("invalid name: letters, digits, . _ - (max 64)".into()); }
    valid_desc(&desc)?;
    if new_name != cur.name && targets.by_name(&new_name).is_some() { return Err(format!("name '{new_name}' already exists")); }
    if new_ip != old_ip {
        if let Some(t) = targets.by_ip(new_ip) { return Err(format!("{new_ip} is already target '{}'", t.name)); }
    }
    let mut p = Profile::load(prof)?;
    if new_ip != old_ip { net::validate_target(new_ip, &servers_of(&p))?; }
    let mut changed_profile = false;
    for r in profile::routes(&p.lines).into_iter().filter(|r| r.ip == old_ip && r.is_host()) {
        let c = comment_for(&p.lines, &r, &new_name, &desc);
        if profile::replace_route(&mut p.lines, old_ip, r.kind, new_ip, Some(&c)) { changed_profile = true; }
    }
    if changed_profile {
        let b = p.save()?;
        println!("profile {} updated; backup {}", p.name, b.display());
    }
    let t = targets.targets.iter_mut().find(|t| t.name == name).expect("checked above");
    *t = Target { name: new_name.clone(), ip: new_ip.to_string(), description: desc };
    targets.save()?;
    println!("target '{new_name}' updated");
    if changed_profile { println!("If connected: `vpn reload` applies it live."); }
    Ok(())
}

fn cmd_forget(name: String, prof: Option<String>) -> Res<()> {
    let mut targets = Targets::load()?;
    let t = targets.by_name(&name).cloned().ok_or_else(|| format!("no target named '{name}'"))?;
    let ip = net::parse_ip(&t.ip)?;
    let mut p = Profile::load(prof)?;
    let mut removed = false;
    for kind in [Kind::Via, Kind::Bypass] {
        removed |= profile::remove_route(&mut p.lines, ip, kind);
    }
    if removed {
        let b = p.save()?;
        println!("route {ip} removed from {}; backup {}", p.name, b.display());
    }
    targets.targets.retain(|x| x.name != name);
    targets.save()?;
    println!("target '{name}' forgotten");
    if removed { println!("If connected: `vpn reload` applies it live."); }
    Ok(())
}

// ---------- reload ----------

fn cmd_reload() -> Res<()> {
    let Some(mut m) = connect_mgmt()? else {
        println!("not running: nothing to do");
        return Ok(());
    };
    let state = m.current_state()?;
    drop(m);
    if state.name != "CONNECTED" {
        return Err(format!("VPN is in state {}, not CONNECTED", state.name));
    }
    let utun = net::find_utun(&state.local_ip).ok_or("cannot find the utun device of the VPN")?;
    let p = Profile::load(Some(saved_profile()))?;
    let want: BTreeMap<Ipv4Addr, Kind> = host_routes(&p).into_iter().collect();
    let have = read_applied().unwrap_or_else(|| {
        eprintln!("note: no record of applied routes; assuming none (existing routes will report an error)");
        BTreeMap::new()
    });
    // (args for /sbin/route, description)
    let mut plan: Vec<(Vec<String>, String)> = vec![];
    for (ip, k) in &have {
        if want.get(ip) != Some(k) {
            plan.push((vec!["-n".into(), "delete".into(), "-host".into(), ip.to_string()], format!("- {ip} ({})", k.label())));
        }
    }
    let mut gw: Option<String> = None;
    for (ip, k) in &want {
        if have.get(ip) == Some(k) { continue; }
        let target = match k {
            Kind::Via => vec!["-interface".to_string(), utun.clone()],
            Kind::Bypass => {
                if gw.is_none() { gw = Some(net::default_gateway()?); }
                vec![gw.clone().unwrap()]
            }
        };
        let mut a: Vec<String> = vec!["-n".into(), "add".into(), "-host".into(), ip.to_string()];
        a.extend(target);
        plan.push((a, format!("+ {ip} ({})", k.label())));
    }
    if plan.is_empty() {
        println!("routes already match {}: nothing to do", p.name);
        return Ok(());
    }
    println!("applying {} change(s) for profile {} on {utun} (sudo):", plan.len(), p.name);
    for (_, d) in &plan { println!("  {d}"); }
    let mut ok = have.clone();
    let mut failed = 0;
    for (args, d) in &plan {
        let st = Command::new("sudo").arg("/sbin/route").args(args).status().ctx("running sudo route")?;
        let ip: Ipv4Addr = args[3].parse().expect("ip");
        if st.success() {
            if args[1] == "delete" { ok.remove(&ip); } else { ok.insert(ip, want[&ip]); }
        } else {
            failed += 1;
            eprintln!("failed: {d}");
        }
    }
    write_applied(&ok)?;
    if failed > 0 {
        return Err(format!("{failed} route change(s) failed; if unsure: `vpn down` then `vpn up`"));
    }
    println!("done");
    Ok(())
}
