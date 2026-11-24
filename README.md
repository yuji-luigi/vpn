# vpn

Small OpenVPN CLI (Rust, no async). Spec: `home_server_setup/docs/vpn.md`. Uses Homebrew `openvpn` through its
management interface (unix socket), so there are no secrets in files or on command lines.

## Commands
| Command | Does |
|---|---|
| `vpn up [profile]` | `sudo openvpn` (fixed options, `--script-security 1`), then username/password (Keychain or prompt) + OTP over the socket |
| `vpn down` | `signal SIGTERM` over the socket, no root |
| `vpn status` | state, profile, utun, VPN IP (no root) |
| `vpn routes [profile]` | route lines: `via VPN` or `bypass` (`net_gateway`) |
| `vpn check <ip>` | `route -n get` and whether it goes through the VPN |
| `vpn add [--ip --name --desc --bypass --no-route]` | add a target and its route line (interactive without flags) |
| `vpn edit <name> [--ip --rename --desc]` / `forget <name>` | change / remove a target and its route line |
| `vpn pick [profile] [--list]` | checkbox picker (space, Enter saves, q quits) |
| `vpn reload` | apply the profile's route lines to the running tunnel with `sudo route` |

Profile = `~/vpn/<name>.ovpn` (only exactly `.ovpn`; `.bak-*` ignored). Omitted = the only one.

## Files
| Path | Holds |
|---|---|
| `~/vpn/<name>.ovpn` | profile (mode 600). Edited only on `add/edit/forget/pick`: backup `<file>.bak-<date>-<time>` first, atomic write |
| `~/.config/vpn/targets.json` | every known server (name, ip, description) |
| `~/.config/vpn/config.json` | `{"profiles":{"<name>":{"username":"..."}}}` |
| `~/.local/state/vpn/` (700) | `mgmt.sock`, `openvpn.log`, `openvpn.pid`, `profile`, `applied-routes` |
| Keychain | service `vpn`, account `<profile>:<username>` (opt-in). The OTP is never saved |

Env overrides (for tests): `VPN_PROFILES_DIR`, `VPN_CONFIG_DIR`, `VPN_STATE_DIR`.

## Which Mac
Same binary on both. Home Mac: split tunnel, `route` lines = via VPN. Travel Mac: full tunnel, `route ... net_gateway`
lines = bypass (use `add --bypass`; the picker follows whichever kind the profile mostly has).

## Safety rules
- Only directive lines outside inline `<ca>/<cert>/<key>` blocks are parsed or printed; rewrites keep every other byte.
- `add` refuses Tailscale 100.64/10, LAN, loopback, link-local and the profile's `remote` server IPs.
- Never run `up`/`reload` from an agent (needs the Mac password, VPN password, OTP).
- `openvpn` runs with `--script-security 1`: a profile's `up`/`down` scripts do not run as root.
