//! Looks for a new release on GitHub and puts it in place of this exe. The running program goes on; the new version
//! starts the next time the app does. The exe is not code-signed, so what vouches for a download is GitHub over HTTPS.
use std::io::{Error, Result};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use windows::Win32::Security::Cryptography::{BCRYPT_SHA256_ALG_HANDLE, BCryptHash};

const RELEASES: &str = concat!(env!("CARGO_PKG_REPOSITORY"), "/releases");

#[derive(Clone, PartialEq, Debug)]
pub enum State {
    Current,
    /// This version is in place and runs from the next start on.
    Ready(String),
    /// GitHub could not be reached, or the download was damaged.
    Failed,
    /// This version is out, but the exe cannot be replaced where it is.
    Stuck(String),
}

/// Windows' own curl, part of every Windows this app runs on. Returns what it prints.
fn curl(args: &[&str]) -> Result<String> {
    const NO_WINDOW: u32 = 0x0800_0000;
    let exe = PathBuf::from(std::env::var_os("SystemRoot").unwrap_or(r"C:\Windows".into())).join(r"System32\curl.exe");
    // -q comes first: no settings file of the user's may change what this does
    let out = Command::new(exe)
        .args(["-q", "-sSfL", "--proto", "=https", "--proto-redir", "=https", "--max-time", "300", "--max-filesize", "50000000"])
        .args(args)
        .creation_flags(NO_WINDOW)
        .output()?;
    if out.status.success() { Ok(String::from_utf8_lossy(&out.stdout).into_owned()) } else { Err(Error::other(String::from_utf8_lossy(&out.stderr))) }
}

/// `1.2.3` as numbers. Anything else is no version, so it never gets into a path or an address.
fn version(s: &str) -> Option<[u32; 3]> {
    let parts: Vec<u32> = s.split('.').map(|p| p.parse().ok()).collect::<Option<_>>()?;
    parts.try_into().ok()
}
/// The version in the address that GitHub's "latest release" link leads to, if it is newer than `mine`.
fn newer(address: &str, mine: &str) -> Result<Option<String>> {
    let tag = address.trim().rsplit_once("/releases/tag/v").map(|a| a.1).and_then(version).ok_or(Error::other("no version"))?;
    Ok((Some(tag) > version(mine)).then(|| tag.map(|n| n.to_string()).join(".")))
}

fn sha256(data: &[u8]) -> Result<String> {
    let mut hash = [0u8; 32];
    unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, data, &mut hash) }.ok()?;
    Ok(hash.iter().map(|b| format!("{b:02x}")).collect())
}

/// Windows lets a running exe be renamed, but not overwritten. The old one stays beside the new one, to go back to.
fn swap(exe: &Path, new: &Path) -> Result<()> {
    let old = exe.with_extension("old.exe");
    std::fs::rename(exe, &old)?;
    std::fs::rename(new, exe).inspect_err(|_| {
        let _ = std::fs::rename(&old, exe);
    })
}

/// Checks once, and updates `exe` if there is something newer than version `mine`. Takes as long as the download.
pub fn run(exe: &Path, mine: &str) -> State {
    let latest = curl(&["-I", "-o", "NUL", "-w", "%{url_effective}", &format!("{RELEASES}/latest")]).and_then(|a| newer(&a, mine));
    let v = match latest {
        Ok(Some(v)) => v,
        Ok(None) => return State::Current,
        Err(_) => return State::Failed,
    };
    let new = exe.with_extension("new.exe");
    if std::fs::write(&new, []).is_err() {
        return State::Stuck(v);
    }
    let address = format!("{RELEASES}/download/v{v}/arctmix.exe");
    let load = || -> Result<()> {
        let sum = curl(&[&format!("{address}.sha256")])?;
        curl(&["-o", &new.to_string_lossy(), &address])?;
        if sum.split_whitespace().next() == Some(&sha256(&std::fs::read(&new)?)?) { Ok(()) } else { Err(Error::other("wrong checksum")) }
    };
    let state = match load() {
        Err(_) => State::Failed,
        Ok(()) if swap(exe, &new).is_err() => State::Stuck(v),
        Ok(()) => return State::Ready(v),
    };
    let _ = std::fs::remove_file(&new);
    state
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("arctmix-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn only_a_higher_version_is_an_update() {
        let at = |v: &str| newer(&format!("https://github.com/nchaudhury/arctmix/releases/tag/{v}"), "0.9.1").ok();
        assert_eq!(at("v0.10.0"), Some(Some("0.10.0".into())), "numbers, not text");
        assert_eq!([at("v0.9.1"), at("v0.9.0"), at("v0.8.9")], [Some(None), Some(None), Some(None)]);
        assert_eq!([at("v1.0"), at("v1.0.0-beta"), at("v1.0.0/../x"), at("")], [None, None, None, None]);
        assert!(newer("https://github.com/login", "0.9.1").is_err());
    }

    #[test]
    fn a_checksum_matches_the_known_one() {
        assert_eq!(sha256(b"abc").unwrap(), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }

    #[test]
    fn a_failed_swap_leaves_the_exe_in_place() {
        let dir = folder("swap");
        let (exe, new, old) = (dir.join("a.exe"), dir.join("a.new.exe"), dir.join("a.old.exe"));
        std::fs::write(&exe, "1").unwrap();
        assert!(swap(&exe, &new).is_err());
        assert_eq!(std::fs::read_to_string(&exe).unwrap(), "1");
        for v in ["2", "3"] {
            std::fs::write(&new, v).unwrap();
            swap(&exe, &new).unwrap();
        }
        assert_eq!([&exe, &old].map(|f| std::fs::read_to_string(f).unwrap()), ["3", "2"]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Replaces a running program by the real latest release: `cargo test live_update -- --ignored`
    #[test]
    #[ignore = "downloads from GitHub"]
    fn live_update() {
        let dir = folder("live");
        let exe = dir.join("app.exe");
        std::fs::copy(r"C:\Windows\System32\PING.EXE", &exe).unwrap();
        let mut running = Command::new(&exe).args(["-n", "60", "127.0.0.1"]).stdout(std::process::Stdio::null()).spawn().unwrap();
        let state = run(&exe, "0.0.1");
        let still = running.try_wait().unwrap().is_none();
        let again = run(&exe, "999.0.0");
        running.kill().unwrap();
        running.wait().unwrap();
        assert!(matches!(state, State::Ready(_)) && still, "{state:?}");
        assert_eq!(again, State::Current);
        assert!(std::fs::metadata(&exe).unwrap().len() > 500_000 && dir.join("app.old.exe").exists() && !dir.join("app.new.exe").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
