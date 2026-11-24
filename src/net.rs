//! Address validation and small wrappers around `route`, `ifconfig`, `netstat`.
use crate::util::*;
use std::collections::BTreeSet;
use std::net::{Ipv4Addr, ToSocketAddrs};
use std::process::Command;

/// Same excluded ranges as the old workvpn-pick.py (plus a few obviously wrong ones).
pub fn forbidden_reason(ip: Ipv4Addr) -> Option<&'static str> {
    let o = ip.octets();
    if o[0] == 100 && (64..128).contains(&o[1]) {
        Some("Tailscale range 100.64.0.0/10")
    } else if o[0] == 10 || (o[0] == 172 && (16..32).contains(&o[1])) || (o[0] == 192 && o[1] == 168) {
        Some("private LAN address")
    } else if ip.is_loopback() {
        Some("loopback address")
    } else if ip.is_link_local() {
        Some("link-local address")
    } else if ip.is_unspecified() || ip.is_broadcast() || ip.is_multicast() {
        Some("not a unicast host address")
    } else {
        None
    }
}

pub fn resolve_v4(host: &str) -> Vec<Ipv4Addr> {
    if let Ok(ip) = host.parse::<Ipv4Addr>() {
        return vec![ip];
    }
    let set: BTreeSet<Ipv4Addr> = (host, 0)
        .to_socket_addrs()
        .map(|it| it.filter_map(|a| match a.ip() { std::net::IpAddr::V4(v) => Some(v), _ => None }).collect())
        .unwrap_or_default();
    set.into_iter().collect()
}

/// IPv4 addresses of the VPN server(s) named by `remote` lines.
pub fn server_ips(remotes: &[String]) -> BTreeSet<Ipv4Addr> {
    remotes.iter().flat_map(|h| resolve_v4(h)).collect()
}

pub fn validate_target(ip: Ipv4Addr, servers: &BTreeSet<Ipv4Addr>) -> Res<()> {
    if let Some(why) = forbidden_reason(ip) {
        return Err(format!("{ip} refused: {why}"));
    }
    if servers.contains(&ip) {
        return Err(format!("{ip} refused: it is the VPN server itself"));
    }
    Ok(())
}

pub fn parse_ip(s: &str) -> Res<Ipv4Addr> {
    s.trim().parse::<Ipv4Addr>().map_err(|_| format!("not a valid IPv4 address: '{s}'"))
}

fn run(cmd: &str, args: &[&str]) -> Res<String> {
    let out = Command::new(cmd).args(args).output().ctx(&format!("running {cmd}"))?;
    if !out.status.success() {
        return Err(format!("{cmd} {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// (interface, gateway) from `route -n get <ip>`.
pub fn route_get(ip: Ipv4Addr) -> Res<(String, Option<String>)> {
    let out = run("route", &["-n", "get", &ip.to_string()])?;
    parse_route_get(&out)
}
pub fn parse_route_get(out: &str) -> Res<(String, Option<String>)> {
    let field = |k: &str| out.lines().find_map(|l| l.trim().strip_prefix(k).map(|v| v.trim().to_string()));
    let iface = field("interface:").ok_or("no interface in `route get` output")?;
    Ok((iface, field("gateway:")))
}

/// utun device that carries `local_ip` (from `ifconfig`).
pub fn find_utun(local_ip: &str) -> Option<String> {
    let out = run("ifconfig", &[]).ok()?;
    parse_ifconfig_utun(&out, local_ip)
}
pub fn parse_ifconfig_utun(out: &str, local_ip: &str) -> Option<String> {
    let mut cur = "";
    for l in out.lines() {
        if !l.starts_with([' ', '\t']) {
            cur = l.split(':').next().unwrap_or("");
        } else if cur.starts_with("utun") {
            let t: Vec<&str> = l.split_whitespace().collect();
            if t.first() == Some(&"inet") && t.get(1) == Some(&local_ip) {
                return Some(cur.to_string());
            }
        }
    }
    None
}

/// Default gateway on a non-tunnel interface (`netstat -rn -f inet`).
pub fn default_gateway() -> Res<String> {
    let out = run("netstat", &["-rn", "-f", "inet"])?;
    out.lines()
        .filter_map(|l| {
            let t: Vec<&str> = l.split_whitespace().collect();
            (t.first() == Some(&"default") && t.len() >= 4 && !t[3].starts_with("utun") && t[1].parse::<Ipv4Addr>().is_ok())
                .then(|| t[1].to_string())
        })
        .next()
        .ok_or_else(|| "no default gateway found outside the VPN".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn ip(s: &str) -> Ipv4Addr { s.parse().unwrap() }

    #[test]
    fn forbidden() {
        for bad in ["100.64.0.1", "100.127.255.1", "100.100.1.1", "10.1.2.3", "172.16.0.1", "172.31.9.9", "192.168.1.1", "127.0.0.1", "169.254.1.1", "0.0.0.0"] {
            assert!(forbidden_reason(ip(bad)).is_some(), "{bad}");
        }
        for ok in ["198.51.100.20", "100.63.0.1", "100.128.0.1", "172.15.0.1", "172.32.0.1", "8.8.8.8"] {
            assert!(forbidden_reason(ip(ok)).is_none(), "{ok}");
        }
    }
    #[test]
    fn validate() {
        let s: BTreeSet<Ipv4Addr> = [ip("198.51.100.10")].into();
        assert!(validate_target(ip("198.51.100.10"), &s).unwrap_err().contains("VPN server"));
        assert!(validate_target(ip("198.51.100.20"), &s).is_ok());
        assert!(parse_ip("1.2.3").is_err());
        assert!(parse_ip("256.1.1.1").is_err());
        assert!(parse_ip("a.b.c.d").is_err());
        assert!(parse_ip(" 1.2.3.4 ").is_ok());
    }
    #[test]
    fn parsers() {
        let r = "   route to: 1.2.3.4\ndestination: default\n    gateway: 192.168.1.1\n  interface: en0\n";
        assert_eq!(parse_route_get(r).unwrap(), ("en0".into(), Some("192.168.1.1".into())));
        let ifc = "lo0: flags=8049\n\tinet 127.0.0.1 netmask 0xff000000\nutun5: flags=8051\n\tinet 10.8.0.6 --> 10.8.0.5 netmask 0xffffffff\nen0: x\n\tinet 192.168.1.5 netmask 0xffffff00\n";
        assert_eq!(parse_ifconfig_utun(ifc, "10.8.0.6").as_deref(), Some("utun5"));
        assert_eq!(parse_ifconfig_utun(ifc, "192.168.1.5"), None);
    }
}
