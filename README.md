# vpn

Small OpenVPN CLI (Rust, no async). Spec: `home_server_setup/docs/vpn.md`. Uses Homebrew `openvpn` through its
management interface (unix socket), so there are no secrets in files or on command lines.

## Install either one first

Download the matching ZIP from [GitHub Releases](https://github.com/yuji-luigi/vpn/releases) (sign in with an account
that can access this private repo). `arm64` is for Apple Silicon. The menu app requires macOS 13 or later;
both tools need Homebrew OpenVPN and your `~/vpn/*.ovpn` profile to connect.

- **CLI first:** unzip `vpn-cli-macos-arm64.zip` and place `vpn` in `~/.local/bin` (put that directory on your
  `PATH`, or call `~/.local/bin/vpn`). Run `brew install gh` and `gh auth login` if needed, then
  `vpn gui install`. It downloads VPN Menu to `~/Applications` without replacing an existing app.
  Launch it with `open "$HOME/Applications/VPN Menu.app"`.
- **App first:** unzip `vpn-menu-macos-arm64.zip`, move `VPN Menu.app` to `~/Applications`, and open it.
  It works on its own. Click **Install CLI…** in the shield menu to copy its bundled CLI to `~/.local/bin/vpn`
  without downloading anything. It will not overwrite a file or symlink there.

The release app is ad-hoc signed, not notarized. For a browser download, macOS may block the first launch.
If you trust the GitHub release you downloaded, use **System Settings → Privacy & Security → Open Anyway**.
For an offline install from a trusted release ZIP, use `vpn gui install --archive /path/to/vpn-menu-macos-arm64.zip`.

## Commands
| Command | Does |
|---|---|
| `vpn up [profile]` | `sudo openvpn` (fixed options, `--script-security 1`), then username/password (Keychain or prompt) + OTP over the socket |
| `vpn down` | `signal SIGTERM` over the socket, no root |
| `vpn status [--json]` | state, profile, utun and VPN IP in text mode; JSON for the menu (no root) |
| `vpn profiles` | list available profile names as JSON |
| `vpn gui install [--archive ZIP]` | download and install VPN Menu to `~/Applications`, or install from a trusted local ZIP |
| `vpn routes [profile]` | route lines: `via VPN` or `bypass` (`net_gateway`) |
| `vpn check <ip>` | `route -n get` and whether it goes through the VPN |
| `vpn add [--ip --name --desc --bypass --no-route]` | add a target and its route line (interactive without flags) |
| `vpn edit <name> [--ip --rename --desc]` / `forget <name>` | change / remove a target and its route line |
| `vpn pick [profile] [--list]` | checkbox picker (space, Enter saves, q quits) |
| `vpn reload` | apply the profile's route lines to the running tunnel with `sudo route` |

Profile = `~/vpn/<name>.ovpn` (only exactly `.ovpn`; `.bak-*` ignored). Omitted = the only one.

## macOS menu bar

`VPN Menu.app` shows a shield in the menu bar and a green dot when the VPN managed by this CLI is connected.
Click the shield and choose a profile. macOS asks for administrator authorization to start OpenVPN, then
VPN Menu uses the same login name, Keychain password, and one-time code flow as the CLI. If entering a new
VPN password, you can save it to the shared Keychain entry after a successful connection. One-time codes
are never saved. Use **Disconnect** in the menu before choosing a different profile. It does not track
connections started by OpenVPN Connect or other VPN apps.

The app uses its bundled CLI and shares the VPN connection, profiles, preferences and Keychain entry with
any standalone CLI. It does not start at login. Quitting VPN Menu does not disconnect the VPN.

### Build from source

With Swift 6 and Rust installed, run `bash macos/install.sh` to build and copy the app to `~/Applications`.
Quit and relaunch VPN Menu after updating it. To build the standalone CLI only, run `cargo build --release`.
To produce both release ZIPs for the build machine's architecture, run `bash macos/install.sh --package /path/to/output`.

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
