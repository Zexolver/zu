use std::{
    env, fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use anyhow::{Result, bail};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Os {
    Linux,
    Android,
    Darwin,
    Windows,
    FreeBsd,
    NetBsd,
    OpenBsd,
    DragonFly,
}

impl Os {
    pub fn name(self) -> &'static str {
        match self {
            Os::Linux => "linux",
            Os::Android => "android (termux)",
            Os::Darwin => "macos",
            Os::Windows => "windows",
            Os::FreeBsd => "freebsd",
            Os::NetBsd => "netbsd",
            Os::OpenBsd => "openbsd",
            Os::DragonFly => "dragonfly",
        }
    }
}

/// Distro families zu knows how to serve, most general first: the first one in a platform's
/// `families` is what `family()` reports (Ubuntu -> debian, Rocky -> fedora).
const KNOWN_FAMILIES: &[&str] = &[
    "debian", "arch", "fedora", "suse", "alpine", "void", "gentoo", "solus", "ubuntu", "rhel", "centos", "opensuse",
];

/// Files a distro's base package ships, for when os-release doesn't name a family zu knows
/// (a derivative with its own `ID` and no `ID_LIKE`). Only distro-owned files under /etc, so a
/// stray foreign package manager (dpkg on Arch, say) can't change the answer.
const FAMILY_MARKERS: &[(&str, &str)] = &[
    ("etc/debian_version", "debian"),
    ("etc/arch-release", "arch"),
    ("etc/fedora-release", "fedora"),
    ("etc/redhat-release", "fedora"),
    ("etc/SUSE-brand", "suse"),
    ("etc/SuSE-release", "suse"),
    ("etc/alpine-release", "alpine"),
    ("etc/gentoo-release", "gentoo"),
    ("etc/solus-release", "solus"),
    ("etc/xbps.d", "void"),
    ("usr/share/xbps.d", "void"),
];

#[derive(Clone, Debug)]
pub struct Platform {
    pub os: Os,
    /// os-release `ID` followed by `ID_LIKE`, lowercased, plus a family inferred from marker
    /// files when those name none zu knows. Empty outside Linux.
    pub families: Vec<String>,
    pub pretty: String,
    /// The marker file a family was inferred from, if os-release alone wasn't enough.
    pub inferred_from: Option<&'static str>,
}

impl Platform {
    pub fn detect() -> Result<Self> {
        let os = match env::consts::OS {
            "linux" if is_termux() => Os::Android,
            "linux" => Os::Linux,
            "android" => Os::Android,
            "macos" => Os::Darwin,
            "windows" => Os::Windows,
            "freebsd" => Os::FreeBsd,
            "netbsd" => Os::NetBsd,
            "openbsd" => Os::OpenBsd,
            "dragonfly" => Os::DragonFly,
            other => bail!("unsupported operating system: {other}"),
        };
        if os != Os::Linux {
            return Ok(Platform { os, families: Vec::new(), pretty: os.name().to_string(), inferred_from: None });
        }
        Ok(Self::linux_from(Path::new("/")))
    }

    /// Linux detection against a filesystem rooted at `root` (a temp dir in tests).
    fn linux_from(root: &Path) -> Self {
        let (mut families, pretty) = fs::read_to_string(root.join("etc/os-release"))
            .or_else(|_| fs::read_to_string(root.join("usr/lib/os-release")))
            .map(|t| parse_os_release(&t))
            .unwrap_or_else(|_| (Vec::new(), "Linux".into()));
        let mut inferred_from = None;
        if !families.iter().any(|f| KNOWN_FAMILIES.contains(&f.as_str()))
            && let Some((file, fam)) = FAMILY_MARKERS.iter().find(|(file, _)| root.join(file).exists())
        {
            families.push(fam.to_string());
            inferred_from = Some(*file);
        }
        Platform { os: Os::Linux, families, pretty, inferred_from }
    }

    /// The distro family zu recognised (`debian`, `arch`, `fedora`, ...), if any.
    pub fn family(&self) -> Option<&'static str> {
        KNOWN_FAMILIES.iter().copied().find(|k| self.families.iter().any(|f| f == k))
    }

    /// Whether a backend scoped to `os` (and, on Linux, `distros`) belongs on this platform.
    /// A distro whose family zu doesn't recognise (unreadable os-release, an unknown `ID` and no
    /// marker file) lets distro-gated backends through, so it still works if the binary is there.
    pub fn matches(&self, os: &[Os], distros: &[&str]) -> bool {
        os.contains(&self.os)
            && (distros.is_empty()
                || self.family().is_none()
                || distros.iter().any(|d| self.families.iter().any(|f| f == d)))
    }
}

/// Termux's prefix. Also checked directly, because `su`/`sudo` and cron drop the env vars.
const TERMUX_PREFIX: &str = "/data/data/com.termux/files/usr";

fn is_termux() -> bool {
    env::var_os("TERMUX_VERSION").is_some()
        || env::var("PREFIX").is_ok_and(|p| p.contains("com.termux"))
        || Path::new(TERMUX_PREFIX).join("bin").is_dir()
}

impl Platform {
    #[cfg(test)]
    pub fn test(os: Os, families: &[&str]) -> Self {
        Platform { os, families: families.iter().map(|f| f.to_string()).collect(), pretty: String::new(), inferred_from: None }
    }
}

pub fn parse_os_release(text: &str) -> (Vec<String>, String) {
    let mut id = String::new();
    let mut like = String::new();
    let mut pretty = String::new();
    for line in text.lines() {
        let Some((k, v)) = line.split_once('=') else { continue };
        let v = v.trim().trim_matches(|c| c == '"' || c == '\'');
        match k.trim() {
            "ID" => id = v.to_lowercase(),
            "ID_LIKE" => like = v.to_lowercase(),
            "PRETTY_NAME" => pretty = v.to_string(),
            _ => {}
        }
    }
    let mut families: Vec<String> = Vec::new();
    for f in std::iter::once(id.as_str()).chain(like.split_whitespace()) {
        if !f.is_empty() && !families.iter().any(|x| x == f) {
            families.push(f.to_string());
        }
    }
    if pretty.is_empty() {
        pretty = "Linux".into();
    }
    (families, pretty)
}

/// Whether the current process has root (unix) or administrator (Windows) rights.
pub fn is_root(os: Os) -> bool {
    let quiet = |mut c: Command| {
        c.stdin(Stdio::null()).stderr(Stdio::null());
        c
    };
    if os == Os::Windows {
        // Only elevated processes can read the LocalService hive.
        return quiet(Command::new("reg"))
            .args(["query", r"HKU\S-1-5-19"])
            .stdout(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
    }
    quiet(Command::new("id"))
        .arg("-u")
        .output()
        .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).trim() == "0")
}

/// Resolve an executable on `PATH` without shelling out. Honors `PATHEXT` on Windows.
pub fn which(bin: &str) -> Option<PathBuf> {
    let paths = env::var_os("PATH")?;
    find_in(env::split_paths(&paths), bin)
}

/// System directories searched after `PATH`: `sudo`'s `secure_path`, cron and some login
/// setups leave out `sbin` or `/usr/local`, which would hide a perfectly good install.
#[cfg(unix)]
const STANDARD_DIRS: &[&str] = &["/usr/local/sbin", "/usr/local/bin", "/usr/sbin", "/usr/bin", "/sbin", "/bin"];
#[cfg(not(unix))]
const STANDARD_DIRS: &[&str] = &[];

/// Like `which`, then the standard system directories, then `extra` (a backend's well-known
/// install locations, see `expand_dir`). The first hit wins, so `PATH` keeps the final say.
pub fn locate(bin: &str, extra: &[&str]) -> Option<PathBuf> {
    which(bin).or_else(|| {
        let dirs = STANDARD_DIRS.iter().map(PathBuf::from).chain(extra.iter().filter_map(|d| expand_dir(d)));
        find_in(dirs, bin)
    })
}

/// `~/x` -> home, `$VAR/x` -> that variable; `None` if it's unset or empty.
fn expand_dir(d: &str) -> Option<PathBuf> {
    let var = |name: &str| env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    if let Some(rest) = d.strip_prefix("~/") {
        return var("HOME").or_else(|| var("USERPROFILE")).map(|h| h.join(rest));
    }
    if let Some(rest) = d.strip_prefix('$') {
        let (name, tail) = rest.split_once('/').unwrap_or((rest, ""));
        return var(name).map(|v| if tail.is_empty() { v } else { v.join(tail) });
    }
    Some(PathBuf::from(d))
}

fn find_in(dirs: impl IntoIterator<Item = PathBuf>, bin: &str) -> Option<PathBuf> {
    let exts: Vec<String> = if cfg!(windows) {
        let pathext = env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into());
        std::iter::once(String::new())
            .chain(pathext.split(';').filter(|e| !e.is_empty()).map(str::to_lowercase))
            .collect()
    } else {
        vec![String::new()]
    };
    dirs.into_iter().find_map(|dir| {
        exts.iter()
            .map(|ext| dir.join(format!("{bin}{ext}")))
            .find(|p| is_executable(p))
    })
}

#[cfg(unix)]
fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable(p: &Path) -> bool {
    // Windows app-execution aliases (e.g. winget.exe) are reparse points that `metadata` rejects.
    fs::symlink_metadata(p).is_ok_and(|m| !m.is_dir())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn os_release_families() {
        let (f, pretty) = parse_os_release(
            "NAME=\"Manjaro Linux\"\nID=manjaro\nID_LIKE=arch\nPRETTY_NAME=\"Manjaro Linux\"\n",
        );
        assert_eq!(f, ["manjaro", "arch"]);
        assert_eq!(pretty, "Manjaro Linux");
        let (f, _) = parse_os_release("ID=ubuntu\nID_LIKE=\"debian\"\n");
        assert_eq!(f, ["ubuntu", "debian"]);
        let (f, _) = parse_os_release("ID=debian\n");
        assert_eq!(f, ["debian"]);
    }

    #[test]
    fn distro_gating() {
        let arch = Platform::test(Os::Linux, &["manjaro", "arch"]);
        assert!(arch.matches(&[Os::Linux], &["arch"]));
        assert!(!arch.matches(&[Os::Linux], &["debian", "ubuntu"]));
        assert!(arch.matches(&[Os::Linux, Os::Darwin], &[]));
        assert!(!arch.matches(&[Os::Windows], &[]));
    }

    fn fake_root(files: &[(&str, &str)]) -> PathBuf {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static N: AtomicUsize = AtomicUsize::new(0);
        let root = env::temp_dir().join(format!("zu-root-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        let _ = fs::remove_dir_all(&root);
        for (path, text) in files {
            let p = root.join(path);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, text).unwrap();
        }
        fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn family_from_os_release_beats_markers() {
        let root = fake_root(&[("etc/os-release", "ID=linuxmint\nID_LIKE=\"ubuntu debian\"\n"), ("etc/arch-release", "")]);
        let p = Platform::linux_from(&root);
        assert_eq!(p.families, ["linuxmint", "ubuntu", "debian"]);
        assert_eq!(p.family(), Some("debian"));
        assert_eq!(p.inferred_from, None);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn family_inferred_for_derivatives_without_id_like() {
        // A Debian derivative that only sets its own ID would otherwise lose apt and pacstall.
        let root = fake_root(&[("etc/os-release", "ID=heroineos\nPRETTY_NAME=\"HeroineOS\"\n"), ("etc/debian_version", "13.0\n")]);
        let p = Platform::linux_from(&root);
        assert_eq!(p.families, ["heroineos", "debian"]);
        assert_eq!(p.family(), Some("debian"));
        assert_eq!(p.inferred_from, Some("etc/debian_version"));
        assert!(p.matches(&[Os::Linux], &["debian", "ubuntu"]));
        assert!(!p.matches(&[Os::Linux], &["arch"]));
        fs::remove_dir_all(root).unwrap();

        // No os-release at all.
        let root = fake_root(&[("etc/arch-release", "")]);
        let p = Platform::linux_from(&root);
        assert_eq!((p.family(), p.pretty.as_str()), (Some("arch"), "Linux"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn unknown_distro_stays_permissive() {
        for files in [&[("etc/os-release", "ID=somethingnew\n")][..], &[]] {
            let root = fake_root(files);
            let p = Platform::linux_from(&root);
            assert_eq!(p.family(), None);
            assert!(p.matches(&[Os::Linux], &["debian"]) && p.matches(&[Os::Linux], &["arch"]));
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[cfg(unix)]
    #[test]
    fn locate_checks_extra_dirs() {
        use std::os::unix::fs::PermissionsExt;
        let root = fake_root(&[("opt/fake/bin/zu-test-tool", "#!/bin/sh\n")]);
        let tool = root.join("opt/fake/bin/zu-test-tool");
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();
        let dir = root.join("opt/fake/bin");
        assert_eq!(locate("zu-test-tool", &[dir.to_str().unwrap()]), Some(tool));
        assert_eq!(locate("zu-test-tool", &[]), None);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn dir_expansion() {
        assert_eq!(expand_dir("/opt/local/bin"), Some(PathBuf::from("/opt/local/bin")));
        assert_eq!(expand_dir("$ZU_SURELY_UNSET_VAR/bin"), None);
        if let Some(home) = env::var_os("HOME").filter(|h| !h.is_empty()) {
            assert_eq!(expand_dir("~/.nix-profile/bin"), Some(PathBuf::from(home).join(".nix-profile/bin")));
        }
    }
}
