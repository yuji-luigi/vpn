use crate::util::*;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const REPO: &str = "yuji-luigi/vpn";
const APP: &str = "VPN Menu.app";
const BUNDLE_ID: &str = "com.yuji-luigi.vpn.menu";

struct Staging(PathBuf);
impl Drop for Staging {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn exists(path: &Path) -> Res<bool> {
    // A dangling symlink is still an existing installation path.
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("checking {}: {e}", path.display())),
    }
}

fn already_installed(path: &Path) {
    println!("{} already exists; left it unchanged.", path.display());
}

fn download(dir: &Path) -> Res<PathBuf> {
    let arch = match std::env::consts::ARCH {
        "aarch64" => "arm64",
        "x86_64" => "x86_64",
        _ => return Err("no VPN Menu release for this architecture".into()),
    };
    let asset = format!("vpn-menu-macos-{arch}.zip");
    let status = Command::new("gh")
        .args(["release", "download", "--repo", REPO, "--pattern", &asset, "--dir"])
        .arg(dir)
        .status()
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => "GitHub CLI required: brew install gh, then gh auth login (use an account with access to yuji-luigi/vpn)".into(),
            _ => format!("running GitHub CLI: {e}"),
        })?;
    if !status.success() {
        return Err(format!(
            "could not download {asset}; check `gh auth status` and https://github.com/{REPO}/releases"
        ));
    }
    Ok(dir.join(asset))
}

pub fn install(archive: Option<PathBuf>) -> Res<()> {
    let applications = home().join("Applications");
    let destination = applications.join(APP);
    if exists(&destination)? {
        already_installed(&destination);
        return Ok(());
    }
    fs::create_dir_all(&applications).ctx("creating ~/Applications")?;
    let output = Command::new("/usr/bin/mktemp")
        .arg("-d")
        .arg(applications.join(".vpn-menu.XXXXXXXX"))
        .output()
        .ctx("creating installation staging directory")?;
    if !output.status.success() {
        return Err("could not create installation staging directory in ~/Applications".into());
    }
    let path = String::from_utf8(output.stdout).ctx("reading staging directory")?;
    let staging = Staging(PathBuf::from(path.trim_end_matches('\n')));
    let archive = match archive {
        Some(path) => fs::canonicalize(path).ctx("opening local VPN Menu archive")?,
        None => download(&staging.0)?,
    };
    let unpacked = staging.0.join("unpacked");
    let status = Command::new("/usr/bin/ditto")
        .args(["-x", "-k"])
        .arg(archive)
        .arg(&unpacked)
        .status()
        .ctx("unpacking VPN Menu")?;
    if !status.success() {
        return Err("could not unpack VPN Menu".into());
    }
    let app = unpacked.join(APP);
    if !app.join("Contents/MacOS/vpn").is_file() {
        return Err("archive does not contain the bundled VPN CLI".into());
    }
    let id = Command::new("/usr/bin/plutil")
        .args(["-extract", "CFBundleIdentifier", "raw", "-o", "-"])
        .arg(app.join("Contents/Info.plist"))
        .output()
        .ctx("checking VPN Menu bundle identifier")?;
    if !id.status.success() || String::from_utf8_lossy(&id.stdout).trim() != BUNDLE_ID {
        return Err("archive does not contain the expected VPN Menu.app".into());
    }
    let verified = Command::new("/usr/bin/codesign")
        .args(["--verify", "--deep", "--strict"])
        .arg(&app)
        .status()
        .ctx("checking VPN Menu code signature")?;
    if !verified.success() {
        return Err("VPN Menu signature verification failed".into());
    }
    if exists(&destination)? {
        already_installed(&destination);
        return Ok(());
    }
    fs::rename(&app, &destination).ctx("installing VPN Menu")?;
    println!("Installed: {}", destination.display());
    println!("Launch it with: open \"$HOME/Applications/VPN Menu.app\"");
    Ok(())
}
