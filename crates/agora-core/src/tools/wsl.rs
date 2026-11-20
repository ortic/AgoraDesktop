//! Running our tools inside the Windows Subsystem for Linux: with this on, `docker` (and, if
//! wanted, local connectors) are started through `wsl.exe` in a distribution of the person's
//! choice, so dev containers need a Docker inside WSL and no Docker Desktop.

use std::process::{Command, Stdio};
use std::sync::RwLock;

/// The setting: which distribution (empty: WSL's default) and whether connectors run there too.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Wsl {
    pub distro: String,
    pub connectors: bool,
}

static WSL: RwLock<Option<Wsl>> = RwLock::new(None);

/// Turns it on (`Some`) or off for everything started from now on.
pub fn set(wsl: Option<Wsl>) {
    *WSL.write().expect("wsl") = wsl;
}

pub fn get() -> Option<Wsl> {
    WSL.read().expect("wsl").clone()
}

/// Whether this computer can offer the setting.
pub fn available() -> bool {
    cfg!(windows) || std::env::var_os("AGORA_WSL_EXE").is_some()
}

fn exe() -> String {
    std::env::var("AGORA_WSL_EXE").unwrap_or_else(|_| "wsl.exe".into())
}

pub(crate) fn quiet(#[allow(unused_mut)] mut c: Command) -> Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // no console window flashing up
        c.creation_flags(0x0800_0000);
    }
    c
}

/// `wsl.exe [-d distro] --exec program`: the program runs in the distribution, without a shell
/// in between, and takes its arguments as they are.
pub fn command(wsl: &Wsl, program: &str) -> Command {
    let mut c = Command::new(exe());
    if !wsl.distro.trim().is_empty() {
        c.args(["-d", wsl.distro.trim()]);
    }
    c.args(["--exec", program]);
    quiet(c)
}

/// `wsl.exe` prints UTF-16 for its own messages (not for what programs inside print).
fn decode(bytes: &[u8]) -> String {
    if bytes.len() >= 2 && bytes.len().is_multiple_of(2) && bytes.iter().skip(1).step_by(2).filter(|b| **b == 0).count() * 4 >= bytes.len() {
        let units: Vec<u16> = bytes.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
        String::from_utf16_lossy(&units).trim_start_matches('\u{feff}').to_string()
    } else {
        String::from_utf8_lossy(bytes).to_string()
    }
}

/// The installed distributions, the default one first.
pub fn distros() -> Result<Vec<String>, String> {
    let out = quiet(Command::new(exe())).args(["-l", "-q"]).stdin(Stdio::null()).output().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            "WSL isn't installed on this computer (`wsl --install`).".to_string()
        } else {
            format!("wsl.exe can't be started: {e}")
        }
    })?;
    let text = decode(&out.stdout);
    let list: Vec<String> = text.lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty() && !l.starts_with("docker-desktop")).collect();
    if !out.status.success() || list.is_empty() {
        return Err("WSL has no Linux distribution yet (`wsl --install -d Ubuntu`).".into());
    }
    Ok(list)
}

/// The user and group id programs run as in the distribution.
pub fn owner(wsl: &Wsl) -> Option<(u32, u32)> {
    let out = command(wsl, "sh").args(["-c", "id -u; id -g"]).stdin(Stdio::null()).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let mut ids = text.split_whitespace().filter_map(|n| n.parse().ok());
    Some((ids.next()?, ids.next()?))
}

/// A Windows path without the `\\?\` that canonical paths carry (docker doesn't take it).
pub fn plain(path: &str) -> String {
    match path.strip_prefix(r"\\?\UNC\") {
        Some(rest) => format!(r"\\{rest}"),
        None => path.strip_prefix(r"\\?\").unwrap_or(path).to_string(),
    }
}

/// A folder of this computer as the distribution sees it: `C:\work\shop` is `/mnt/c/work/shop`,
/// `\\wsl.localhost\Ubuntu\home\ada\shop` is `/home/ada/shop`. Paths that are Linux paths
/// already stay as they are.
pub fn path(windows: &str, wsl: &Wsl) -> Result<String, String> {
    let p = plain(windows);
    if p.starts_with('/') {
        return Ok(p);
    }
    if let Some(rest) = p.strip_prefix(r"\\") {
        let mut parts = rest.split('\\');
        let (host, distro) = (parts.next().unwrap_or_default(), parts.next().unwrap_or_default());
        if !host.eq_ignore_ascii_case("wsl.localhost") && !host.eq_ignore_ascii_case("wsl$") {
            return Err(format!("{p} is on a network share, which WSL can't mount for a dev container. Open a folder on this computer or inside WSL."));
        }
        let wanted = wsl.distro.trim();
        if !wanted.is_empty() && !distro.eq_ignore_ascii_case(wanted) {
            return Err(format!(
                "this folder is in the WSL distribution {distro}, but the app is set to run in {wanted}. Choose {distro} in the settings, or open a folder of {wanted}."
            ));
        }
        let inside: Vec<&str> = parts.filter(|s| !s.is_empty()).collect();
        return Ok(format!("/{}", inside.join("/")));
    }
    let mut chars = p.chars();
    match (chars.next(), chars.next()) {
        (Some(drive), Some(':')) if drive.is_ascii_alphabetic() => {
            let rest: Vec<&str> = p[2..].split(['\\', '/']).filter(|s| !s.is_empty()).collect();
            Ok(format!("/mnt/{}/{}", drive.to_ascii_lowercase(), rest.join("/")).trim_end_matches('/').to_string())
        }
        _ => Err(format!("{p}: not a path WSL can reach")),
    }
}

/// What docker is told to mount for a project folder.
pub fn mount_source(folder: &std::path::Path) -> Result<String, String> {
    let text = folder.display().to_string();
    match get() {
        Some(w) => path(&text, &w),
        None => Ok(plain(&text)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_paths_as_wsl_sees_them() {
        let any = Wsl::default();
        assert_eq!(path(r"C:\work\shop api", &any).unwrap(), "/mnt/c/work/shop api");
        assert_eq!(path(r"\\?\D:\src\", &any).unwrap(), "/mnt/d/src");
        assert_eq!(path(r"E:\", &any).unwrap(), "/mnt/e");
        assert_eq!(path(r"\\wsl.localhost\Ubuntu\home\ada\shop", &any).unwrap(), "/home/ada/shop");
        assert_eq!(path(r"\\?\UNC\wsl$\Ubuntu-24.04\srv", &any).unwrap(), "/srv");
        assert_eq!(path("/home/ada/shop", &any).unwrap(), "/home/ada/shop");
        // another distribution than the one chosen, and shares WSL can't see
        let ubuntu = Wsl { distro: "Ubuntu".into(), connectors: false };
        assert_eq!(path(r"\\wsl.localhost\ubuntu\home\ada", &ubuntu).unwrap(), "/home/ada");
        assert!(path(r"\\wsl.localhost\Debian\home\ada", &ubuntu).unwrap_err().contains("Debian"));
        assert!(path(r"\\fileserver\projects\shop", &any).unwrap_err().contains("network share"));
        assert!(path("shop", &any).is_err());
    }

    #[test]
    fn canonical_windows_paths_lose_their_prefix() {
        assert_eq!(plain(r"\\?\C:\work\shop"), r"C:\work\shop");
        assert_eq!(plain(r"\\?\UNC\server\share\x"), r"\\server\share\x");
        assert_eq!(plain("/home/ada"), "/home/ada");
    }

    #[test]
    fn wsl_lists_in_utf16() {
        let utf16: Vec<u8> = "Ubuntu\r\nDebian\r\n".encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert_eq!(decode(&utf16).lines().collect::<Vec<_>>(), ["Ubuntu", "Debian"]);
        assert_eq!(decode(b"Ubuntu\n"), "Ubuntu\n");
    }

    #[test]
    fn the_command_names_the_distribution() {
        let c = command(&Wsl { distro: "Ubuntu".into(), connectors: false }, "docker");
        assert_eq!(c.get_args().map(|a| a.to_string_lossy().to_string()).collect::<Vec<_>>(), ["-d", "Ubuntu", "--exec", "docker"]);
        let c = command(&Wsl::default(), "docker");
        assert_eq!(c.get_args().count(), 2);
    }
}
