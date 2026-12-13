//! Updates of the app itself: the releases on GitHub (a zip per platform with a `.sha256`
//! beside it, see `.github/workflows/release.yml`). An update puts the new programs in place of
//! the running ones (which only works where a running program may be renamed, as on Windows
//! and Linux); they start with the next start, or with [`restart`].

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use sha2::{Digest, Sha256};

/// Where the releases are.
pub const REPOSITORY: &str = "ortic/AgoraDesktop";

/// The programs a release has (without `.exe`).
const PROGRAMS: [&str; 2] = ["agora-desktop", "agora-agent"];

/// A release newer than this one.
#[derive(Debug, Clone, PartialEq)]
pub struct Release {
    /// e.g. `0.2.0`
    pub version: String,
    /// the release's page, for its notes or a download by hand
    pub page: String,
    pub notes: String,
    /// the zip for this computer, if the release has one
    pub zip: Option<Asset>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Asset {
    pub name: String,
    pub url: String,
    pub size: u64,
    /// the `.sha256` beside it
    pub checksum_url: Option<String>,
}

#[derive(Deserialize)]
struct GhRelease {
    tag_name: String,
    html_url: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
    size: u64,
}

fn agent(timeout: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .timeout_connect(Some(Duration::from_secs(15)))
        .user_agent(concat!("AgoraDesktop/", env!("CARGO_PKG_VERSION")))
        .tls_config(ureq::tls::TlsConfig::builder().root_certs(ureq::tls::RootCerts::PlatformVerifier).build())
        .build()
        .into()
}

/// The name part of this computer in the zips' names (`windows-x64`), if releases are made for it.
pub fn platform() -> Option<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => Some("windows-x64"),
        ("windows", "aarch64") => Some("windows-arm64"),
        _ => None,
    }
}

/// The newest release, if it is newer than this program.
pub fn check() -> Result<Option<Release>> {
    let url = format!("https://api.github.com/repos/{REPOSITORY}/releases/latest");
    let mut res = agent(Duration::from_secs(30))
        .get(&url)
        .header("Accept", "application/vnd.github+json")
        .call()
        .map_err(|e| anyhow::anyhow!("GitHub can't be asked for updates: {e}"))?;
    let latest: GhRelease = res.body_mut().read_json().context("GitHub's answer about the releases")?;
    Ok(newer(latest, crate::APP_VERSION, platform()))
}

fn newer(latest: GhRelease, current: &str, platform: Option<&str>) -> Option<Release> {
    let version = latest.tag_name.trim_start_matches('v').to_string();
    if !is_newer(&version, current) {
        return None;
    }
    let zip = platform.and_then(|p| {
        let a = latest.assets.iter().find(|a| a.name.ends_with(&format!("-{p}.zip")))?;
        let sum = format!("{}.sha256", a.name);
        Some(Asset {
            name: a.name.clone(),
            url: a.browser_download_url.clone(),
            size: a.size,
            checksum_url: latest.assets.iter().find(|s| s.name == sum).map(|s| s.browser_download_url.clone()),
        })
    });
    Some(Release { version, page: latest.html_url, notes: latest.body.unwrap_or_default(), zip })
}

/// `0.10.0` is newer than `0.9.1`; a pre-release (`1.0.0-rc1`) is older than its release.
pub fn is_newer(candidate: &str, current: &str) -> bool {
    fn parse(v: &str) -> (Vec<u64>, bool) {
        let v = v.trim().trim_start_matches('v');
        let (main, pre) = v.split_once('-').map_or((v, false), |(m, _)| (m, true));
        (main.split('.').map(|p| p.parse().unwrap_or(0)).collect(), pre)
    }
    let (mut a, a_pre) = parse(candidate);
    let (mut b, b_pre) = parse(current);
    let n = a.len().max(b.len());
    a.resize(n, 0);
    b.resize(n, 0);
    a > b || (a == b && b_pre && !a_pre)
}

/// The folder the running programs are in.
fn program_dir() -> Result<PathBuf> {
    let exe = std::env::current_exe().context("where this program is")?;
    let exe = exe.canonicalize().unwrap_or(exe);
    exe.parent().map(Path::to_path_buf).context("the folder of this program")
}

fn program(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX))
}

/// Downloads `release`, checks it and puts its programs in place of these. `progress` gets the
/// bytes downloaded so far and the size. Returns the folder of the programs (where
/// [`restart`] finds the new one).
pub fn install(release: &Release, mut progress: impl FnMut(u64, u64)) -> Result<PathBuf> {
    let Some(zip) = &release.zip else {
        bail!("Version {} has no download for this computer: see {}", release.version, release.page);
    };
    let http = agent(Duration::from_secs(30 * 60));
    let mut res = http.get(&zip.url).call().map_err(|e| anyhow::anyhow!("{} can't be downloaded: {e}", zip.name))?;
    let mut data = Vec::with_capacity(zip.size as usize);
    let mut reader = res.body_mut().as_reader();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = reader.read(&mut buf).with_context(|| format!("downloading {}", zip.name))?;
        if n == 0 {
            break;
        }
        data.extend_from_slice(&buf[..n]);
        progress(data.len() as u64, zip.size);
    }
    if let Some(url) = &zip.checksum_url {
        let mut res = http.get(url).call().map_err(|e| anyhow::anyhow!("the checksum of {} can't be downloaded: {e}", zip.name))?;
        let text = res.body_mut().read_to_string().context("the checksum")?;
        verify(&data, &text)?;
    }
    let dir = program_dir()?;
    replace(&dir, &unpack(&data)?)?;
    installed::set_version(&dir, &release.version);
    Ok(dir)
}

/// The installer's entry in Windows' installed apps (`installer/agora-desktop.iss`), whose
/// version a self-update keeps up to date.
mod installed {
    use std::path::Path;

    /// The uninstall key Inno Setup makes from the installer's AppId.
    #[cfg_attr(not(windows), allow(dead_code))]
    const KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\{6F3B2A9E-4C1D-4E8B-9A27-5D0C8E1F7B34}_is1";

    /// Sets the entry's version if the installer installed the programs of `dir` (not for a
    /// copy unzipped elsewhere). Best effort: the update has worked either way.
    #[cfg(windows)]
    pub fn set_version(dir: &Path, version: &str) {
        let Some(out) = reg(&["query", KEY, "/v", "InstallLocation"]) else { return };
        let Some(location) = value(&out, "InstallLocation") else { return };
        if !same_dir(Path::new(&location), dir) {
            return;
        }
        let _ = reg(&["add", KEY, "/v", "DisplayVersion", "/t", "REG_SZ", "/d", version, "/f"]);
    }

    #[cfg(not(windows))]
    pub fn set_version(_dir: &Path, _version: &str) {}

    #[cfg(windows)]
    fn reg(args: &[&str]) -> Option<String> {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let out = std::process::Command::new("reg").args(args).creation_flags(CREATE_NO_WINDOW).output().ok()?;
        out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    fn same_dir(a: &Path, b: &Path) -> bool {
        let norm = |p: &Path| {
            let p = p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
            p.to_string_lossy().trim_start_matches(r"\\?\").trim_end_matches(['\\', '/']).to_lowercase()
        };
        norm(a) == norm(b)
    }

    /// A value of `reg query`'s output (`    Name    REG_SZ    data`).
    #[cfg_attr(not(windows), allow(dead_code))]
    fn value(output: &str, name: &str) -> Option<String> {
        output.lines().find_map(|line| {
            let rest = line.trim_start().strip_prefix(name)?;
            let rest = rest.trim_start().strip_prefix("REG_SZ")?;
            Some(rest.trim().to_string())
        })
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn reads_reg_query() {
            let out = format!("\r\n{KEY}\r\n    InstallLocation    REG_SZ    C:\\Users\\a b\\AppData\\Local\\Programs\\Agora Desktop\\\r\n\r\n");
            assert_eq!(value(&out, "InstallLocation").as_deref(), Some(r"C:\Users\a b\AppData\Local\Programs\Agora Desktop\"));
            assert_eq!(value(&out, "DisplayVersion"), None);
            assert!(same_dir(Path::new(r"C:\X\Agora Desktop\"), Path::new(r"c:\x\agora desktop")));
        }
    }
}

/// Compares `data` with a `sha256sum` line (`<hex>  <file>`).
fn verify(data: &[u8], checksum: &str) -> Result<()> {
    let want = checksum.split_whitespace().next().unwrap_or_default().to_ascii_lowercase();
    let got: String = Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect();
    if want != got {
        bail!("the download is damaged (its checksum doesn't match); nothing was changed");
    }
    Ok(())
}

/// The programs in a release's zip (in a folder of its own, with `/` or `\` in the names).
fn unpack(data: &[u8]) -> Result<Vec<(&'static str, Vec<u8>)>> {
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(data)).context("the download isn't a zip")?;
    let mut found = Vec::new();
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        let file = entry.name().rsplit(['/', '\\']).next().unwrap_or_default().to_string();
        if let Some(name) = PROGRAMS.iter().find(|p| file == format!("{p}{}", std::env::consts::EXE_SUFFIX)) {
            let mut bytes = Vec::with_capacity(entry.size() as usize);
            entry.read_to_end(&mut bytes)?;
            found.push((*name, bytes));
        }
    }
    if !found.iter().any(|(n, _)| *n == PROGRAMS[0]) {
        bail!("the download has no {}{}", PROGRAMS[0], std::env::consts::EXE_SUFFIX);
    }
    Ok(found)
}

/// Writes the new programs beside the old ones, then swaps them: a running program can't be
/// overwritten, but renamed (to `….old`, removed with the next start by [`clean_up`]). Puts
/// everything back when a step fails.
fn replace(dir: &Path, programs: &[(&str, Vec<u8>)]) -> Result<()> {
    let mut written = Vec::new();
    for (name, bytes) in programs {
        let new = program(dir, name).with_extension("new");
        let write = || -> std::io::Result<()> {
            let mut f = std::fs::File::create(&new)?;
            f.write_all(bytes)?;
            f.sync_all()?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&new, std::fs::Permissions::from_mode(0o755))?;
            }
            Ok(())
        };
        if let Err(e) = write() {
            for p in &written {
                let _ = std::fs::remove_file(p);
            }
            let _ = std::fs::remove_file(&new);
            bail!("{} can't be written ({e}): is the folder of the app writable?", new.display());
        }
        written.push(new);
    }
    let mut swapped: Vec<(PathBuf, PathBuf)> = Vec::new();
    for (name, _) in programs {
        let current = program(dir, name);
        let old = old_path(&current);
        let new = current.with_extension("new");
        let _ = std::fs::remove_file(&old);
        let step = (|| -> std::io::Result<()> {
            if current.exists() {
                std::fs::rename(&current, &old)?;
            }
            std::fs::rename(&new, &current)
        })();
        if let Err(e) = step {
            // back to how it was
            if old.exists() && !current.exists() {
                let _ = std::fs::rename(&old, &current);
            }
            for (current, old) in swapped.iter().rev() {
                let _ = std::fs::remove_file(current);
                let _ = std::fs::rename(old, current);
            }
            for p in &written {
                let _ = std::fs::remove_file(p);
            }
            bail!("{} can't be replaced: {e}", current.display());
        }
        swapped.push((current, old));
    }
    Ok(())
}

fn old_path(program: &Path) -> PathBuf {
    let mut s = program.as_os_str().to_owned();
    s.push(".old");
    PathBuf::from(s)
}

/// Removes what an update left of the programs before it (they ran while it happened).
pub fn clean_up() {
    let Ok(dir) = program_dir() else { return };
    for name in PROGRAMS {
        let _ = std::fs::remove_file(old_path(&program(&dir, name)));
    }
}

/// Starts the (new) program `name` of `dir` with these arguments; the caller ends itself then.
pub fn restart(dir: &Path, name: &str) -> Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    std::process::Command::new(program(dir, name)).args(args).spawn().with_context(|| format!("{name} can't be started"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        assert!(is_newer("0.2.0", "0.1.0"));
        assert!(is_newer("v0.10.0", "0.9.1"));
        assert!(is_newer("1.0", "0.9.9"));
        assert!(is_newer("1.0.0", "1.0.0-rc1"));
        assert!(!is_newer("1.0.0-rc1", "1.0.0"));
        assert!(!is_newer("0.1.0", "0.1.0"));
        assert!(!is_newer("0.1.0", "0.2.0"));
    }

    fn release(tag: &str) -> GhRelease {
        let asset = |name: &str| GhAsset { name: name.into(), browser_download_url: format!("https://x/{name}"), size: 7 };
        GhRelease {
            tag_name: tag.into(),
            html_url: "https://x/rel".into(),
            body: Some("notes".into()),
            assets: vec![
                asset(&format!("AgoraDesktop-{tag}-windows-arm64.zip")),
                asset(&format!("AgoraDesktop-{tag}-windows-arm64.zip.sha256")),
                asset(&format!("AgoraDesktop-{tag}-windows-x64.zip")),
                asset(&format!("AgoraDesktop-{tag}-windows-x64.zip.sha256")),
            ],
        }
    }

    #[test]
    fn picks_the_zip_of_this_computer() {
        assert_eq!(newer(release("v0.1.0"), "0.1.0", Some("windows-x64")), None);
        let r = newer(release("v0.2.0"), "0.1.0", Some("windows-x64")).unwrap();
        assert_eq!(r.version, "0.2.0");
        let zip = r.zip.unwrap();
        assert_eq!(zip.name, "AgoraDesktop-v0.2.0-windows-x64.zip");
        assert_eq!(zip.checksum_url.as_deref(), Some("https://x/AgoraDesktop-v0.2.0-windows-x64.zip.sha256"));
        // newer, but nothing to install here
        assert_eq!(newer(release("v0.2.0"), "0.1.0", None).unwrap().zip, None);
    }

    fn zip_of(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        let mut w = zip::ZipWriter::new(&mut out);
        for (name, bytes) in files {
            w.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
            w.write_all(bytes).unwrap();
        }
        w.finish().unwrap();
        out.into_inner()
    }

    #[test]
    fn unpacks_checks_and_swaps() {
        let exe = std::env::consts::EXE_SUFFIX;
        let data = zip_of(&[
            (&format!("AgoraDesktop-v9-windows-x64\\agora-desktop{exe}"), b"new desktop"),
            (&format!("AgoraDesktop-v9-windows-x64/agora-agent{exe}"), b"new agent"),
            ("AgoraDesktop-v9-windows-x64/README.md", b"readme"),
        ]);
        let sum: String = Sha256::digest(&data).iter().map(|b| format!("{b:02x}")).collect();
        verify(&data, &format!("{}  x.zip\r\n", sum.to_uppercase())).unwrap();
        assert!(verify(&data, "00  x.zip").is_err());
        let programs = unpack(&data).unwrap();
        assert_eq!(programs.len(), 2);
        assert!(unpack(&zip_of(&[("README.md", b"x")])).is_err());

        let dir = std::env::temp_dir().join(format!("agora-update-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(program(&dir, "agora-desktop"), b"old desktop").unwrap();
        std::fs::write(program(&dir, "agora-agent"), b"old agent").unwrap();
        replace(&dir, &programs).unwrap();
        assert_eq!(std::fs::read(program(&dir, "agora-desktop")).unwrap(), b"new desktop");
        assert_eq!(std::fs::read(program(&dir, "agora-agent")).unwrap(), b"new agent");
        assert_eq!(std::fs::read(old_path(&program(&dir, "agora-desktop"))).unwrap(), b"old desktop");
        assert!(!program(&dir, "agora-agent").with_extension("new").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
