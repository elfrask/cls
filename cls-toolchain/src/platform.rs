//! Operating-system specific paths, search directories and process helpers.
//!
//! Everything here is safe `std` code. No `unsafe`, no shell interpolation:
//! external tools are invoked with `Command` and explicit arguments.

use std::env;
#[cfg(unix)]
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

/// Coarse host family, useful for deterministic tests of the path tables.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OsFamily {
    Windows,
    Linux,
    MacOs,
    Other,
}

impl OsFamily {
    pub fn current() -> Self {
        #[cfg(target_os = "windows")]
        {
            Self::Windows
        }
        #[cfg(target_os = "linux")]
        {
            Self::Linux
        }
        #[cfg(target_os = "macos")]
        {
            Self::MacOs
        }
        #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
        {
            Self::Other
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Windows => "windows",
            Self::Linux => "linux",
            Self::MacOs => "macos",
            Self::Other => "unknown",
        }
    }

    pub fn from_name(name: &str) -> Self {
        match name.trim().to_ascii_lowercase().as_str() {
            "windows" | "win" | "win32" | "win64" => Self::Windows,
            "linux" | "gnu" => Self::Linux,
            "macos" | "mac" | "osx" | "darwin" => Self::MacOs,
            _ => Self::Other,
        }
    }
}

/// Canonical name of the host OS: `windows`, `linux`, `macos` or `unknown`.
pub fn current_os() -> String {
    OsFamily::current().as_str().to_owned()
}

/// Canonical Rust-style architecture name: `x86_64`, `aarch64`, `x86`, ...
pub fn current_arch() -> String {
    #[cfg(target_arch = "x86_64")]
    {
        "x86_64".to_owned()
    }
    #[cfg(target_arch = "aarch64")]
    {
        "aarch64".to_owned()
    }
    #[cfg(target_arch = "x86")]
    {
        "x86".to_owned()
    }
    #[cfg(target_arch = "arm")]
    {
        "arm".to_owned()
    }
    #[cfg(not(any(
        target_arch = "x86_64",
        target_arch = "aarch64",
        target_arch = "x86",
        target_arch = "arm"
    )))]
    {
        env::consts::ARCH.to_owned()
    }
}

/// Appends `.exe` on Windows if the name does not already have it.
pub fn tool_filename(name: &str) -> String {
    if cfg!(windows) && !name.to_ascii_lowercase().ends_with(".exe") {
        format!("{name}.exe")
    } else {
        name.to_owned()
    }
}

/// `$HOME`/`%USERPROFILE%`, using `dirs` first and std fallbacks.
pub fn home_dir() -> Option<PathBuf> {
    dirs::home_dir().or_else(|| {
        let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
        env_path(var)
    })
}

/// Default root for managed toolchains: `~/.cls/toolchains`.
///
/// Falls back to `.cls/toolchains` relative to the current directory when the
/// home directory cannot be determined (rare, but keeps the API infallible).
pub fn default_install_root() -> PathBuf {
    home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".cls")
        .join("toolchains")
}

/// A non-empty environment variable as a path.
pub fn env_path(name: &str) -> Option<PathBuf> {
    env::var_os(name)
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
}

/// Directories listed in `PATH`, in order and deduplicated.
pub fn path_dirs() -> Vec<PathBuf> {
    let dirs = env::var_os("PATH")
        .map(|value| env::split_paths(&value).collect::<Vec<_>>())
        .unwrap_or_default();
    dedupe_paths(dirs)
}

/// Stable, case-normalized key for path equality.
///
/// Windows filesystems are case-insensitive, so paths are lowercased there.
/// Trailing separators and `\\` vs `/` are normalized without touching the
/// filesystem.
pub fn path_key(path: &Path) -> String {
    let mut key = path.to_string_lossy().replace('\\', "/");
    while key.len() > 1 && key.ends_with('/') {
        key.pop();
    }
    if cfg!(windows) {
        key.to_ascii_lowercase()
    } else {
        key
    }
}

/// Removes duplicate paths, preserving the first occurrence.
pub fn dedupe_paths(paths: impl IntoIterator<Item = PathBuf>) -> Vec<PathBuf> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for path in paths {
        if seen.insert(path_key(&path)) {
            out.push(path);
        }
    }
    out
}

/// Well-known LLVM prefixes for the current host.
pub fn standard_prefixes() -> Vec<PathBuf> {
    standard_prefixes_for(OsFamily::current())
}

/// Well-known LLVM prefixes for a given host family.
///
/// The table intentionally contains only *possible* locations; callers must
/// check that they exist before probing them.
pub fn standard_prefixes_for(os: OsFamily) -> Vec<PathBuf> {
    let mut prefixes = Vec::new();
    match os {
        OsFamily::Windows => {
            let program_files =
                env_path("ProgramFiles").unwrap_or_else(|| PathBuf::from(r"C:\Program Files"));
            prefixes.push(program_files.join("LLVM"));

            let program_files_x86 = env_path("ProgramFiles(x86)")
                .unwrap_or_else(|| PathBuf::from(r"C:\Program Files (x86)"));
            prefixes.push(program_files_x86.join("LLVM"));

            if let Some(local) = env_path("LOCALAPPDATA") {
                prefixes.push(local.join("Programs").join("LLVM"));
            } else if let Some(profile) = env_path("USERPROFILE") {
                prefixes.push(
                    profile
                        .join("AppData")
                        .join("Local")
                        .join("Programs")
                        .join("LLVM"),
                );
            }

            prefixes.push(PathBuf::from(r"C:\LLVM"));
        }
        OsFamily::Linux => {
            prefixes.push(PathBuf::from("/usr/local/opt/llvm"));
            prefixes.push(PathBuf::from("/opt/llvm"));
            prefixes.push(PathBuf::from("/usr/local"));
            prefixes.push(PathBuf::from("/usr"));

            // Debian/Ubuntu install versioned SDKs as /usr/lib/llvm-<major>.
            #[cfg(target_os = "linux")]
            {
                prefixes.extend(scan_versioned_llvm_prefixes(Path::new("/usr/lib")));
            }
        }
        OsFamily::MacOs => {
            prefixes.push(PathBuf::from("/opt/homebrew/opt/llvm"));
            prefixes.push(PathBuf::from("/usr/local/opt/llvm"));
            prefixes.push(PathBuf::from("/opt/local"));
            prefixes.push(PathBuf::from("/opt/homebrew"));
            prefixes.push(PathBuf::from("/usr/local"));
            prefixes.push(PathBuf::from("/usr"));
            prefixes.push(PathBuf::from("/Library/Developer/CommandLineTools/usr"));
            prefixes.push(PathBuf::from(
                "/Applications/Xcode.app/Contents/Developer/Toolchains/XcodeDefault.xctoolchain/usr",
            ));

            // Homebrew versioned formulae: llvm@23, llvm@20, ...
            #[cfg(target_os = "macos")]
            {
                prefixes.extend(scan_homebrew_llvm_prefixes(Path::new("/opt/homebrew/opt")));
                prefixes.extend(scan_homebrew_llvm_prefixes(Path::new("/usr/local/opt")));
            }
        }
        OsFamily::Other => {}
    }
    dedupe_paths(prefixes)
}

/// Bin directories corresponding to [`standard_prefixes`].
pub fn standard_bin_dirs() -> Vec<PathBuf> {
    standard_bin_dirs_for(OsFamily::current())
}

/// Bin directories for a given host family.
pub fn standard_bin_dirs_for(os: OsFamily) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = standard_prefixes_for(os)
        .into_iter()
        .map(|prefix| prefix.join("bin"))
        .collect();
    match os {
        OsFamily::Windows => {}
        OsFamily::Linux => {
            dirs.push(PathBuf::from("/usr/local/bin"));
            dirs.push(PathBuf::from("/usr/bin"));
        }
        OsFamily::MacOs => {
            dirs.push(PathBuf::from("/opt/homebrew/bin"));
            dirs.push(PathBuf::from("/opt/local/bin"));
            dirs.push(PathBuf::from("/usr/local/bin"));
            dirs.push(PathBuf::from("/usr/bin"));
        }
        OsFamily::Other => {}
    }
    dedupe_paths(dirs)
}

/// Extra package-manager prefixes that are not part of the official layout.
pub fn known_prefixes() -> Vec<PathBuf> {
    let mut prefixes = Vec::new();
    if cfg!(windows) {
        let chocolatey = env_path("ChocolateyInstall")
            .or_else(|| env_path("ProgramData").map(|p| p.join("chocolatey")))
            .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData\chocolatey"));
        prefixes.push(chocolatey.join("lib").join("llvm"));
        prefixes.push(
            chocolatey
                .join("lib")
                .join("llvm")
                .join("tools")
                .join("llvm"),
        );

        if let Some(profile) = env_path("USERPROFILE") {
            prefixes.push(
                profile
                    .join("scoop")
                    .join("apps")
                    .join("llvm")
                    .join("current"),
            );
        }
    }
    dedupe_paths(prefixes)
}

#[cfg(target_os = "linux")]
fn scan_versioned_llvm_prefixes(lib_root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(entries) = fs::read_dir(lib_root) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_string();
            let looks_versioned = name
                .strip_prefix("llvm-")
                .and_then(|rest| rest.chars().next())
                .is_some_and(|c| c.is_ascii_digit());
            if looks_versioned {
                out.push(path);
            }
        }
    }
    out.sort();
    out
}

#[cfg(target_os = "macos")]
fn scan_homebrew_llvm_prefixes(opt_root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(entries) = fs::read_dir(opt_root) {
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_string();
            if path.is_dir() && (name == "llvm" || name.starts_with("llvm@")) {
                out.push(path);
            }
        }
    }
    out.sort();
    out
}

/// Output of a short-lived external command.
#[derive(Debug, Clone)]
pub(crate) struct CommandOutput {
    pub success: bool,
    pub stdout: String,
}

impl CommandOutput {
    pub fn stdout_trimmed(&self) -> &str {
        self.stdout.trim()
    }
}

/// Runs a command with a hard timeout and captured output.
///
/// The timeout is deliberately short (2-3 s): all probes are tiny metadata
/// queries (`llvm-config --version`, `clang --version`, `xcrun --find`).
/// Returns `None` on spawn failure, timeout, or unreadable output.
pub(crate) fn run_command(
    program: &Path,
    args: &[&str],
    timeout: Duration,
) -> Option<CommandOutput> {
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = command.spawn().ok()?;
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                thread::sleep(Duration::from_millis(10));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }

    let output = child.wait_with_output().ok()?;
    let mut stdout = String::new();
    let mut out_reader = output.stdout.as_slice();
    let _ = out_reader.read_to_string(&mut stdout);
    Some(CommandOutput {
        success: output.status.success(),
        stdout,
    })
}

/// Whether a file looks executable without opening it.
///
/// This avoids trying to spawn placeholder `llvm-config` files in tests and
/// non-executable symlinks in broken installations.
pub(crate) fn is_runnable(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(path)
            .map(|m| m.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    }
    #[cfg(windows)]
    {
        path.extension()
            .map(|ext| {
                let ext = ext.to_string_lossy().to_ascii_lowercase();
                matches!(ext.as_str(), "exe" | "bat" | "cmd" | "com")
            })
            .unwrap_or(false)
    }
    #[cfg(not(any(unix, windows)))]
    {
        true
    }
}

/// `xcrun --find <tool>` on macOS. Returns `None` off macOS.
#[cfg(target_os = "macos")]
pub(crate) fn xcrun_find(tool: &str) -> Option<PathBuf> {
    let output = run_command(
        Path::new("xcrun"),
        &["--find", tool],
        Duration::from_secs(3),
    )?;
    if !output.success {
        return None;
    }
    let path = PathBuf::from(output.stdout_trimmed());
    path.is_file().then_some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_platform_is_consistent() {
        let os = current_os();
        assert!(matches!(
            os.as_str(),
            "windows" | "linux" | "macos" | "unknown"
        ));
        assert!(!current_arch().is_empty());
        assert_eq!(tool_filename("clang").ends_with(".exe"), cfg!(windows));
    }

    #[test]
    fn os_family_names_round_trip() {
        assert_eq!(OsFamily::from_name("Windows"), OsFamily::Windows);
        assert_eq!(OsFamily::from_name("win64"), OsFamily::Windows);
        assert_eq!(OsFamily::from_name("Linux"), OsFamily::Linux);
        assert_eq!(OsFamily::from_name("Darwin"), OsFamily::MacOs);
        assert_eq!(OsFamily::from_name("plan9"), OsFamily::Other);
    }

    #[cfg(windows)]
    #[test]
    fn windows_standard_prefixes_cover_official_and_user_installs() {
        let prefixes = standard_prefixes_for(OsFamily::Windows);
        let lower: Vec<String> = prefixes
            .iter()
            .map(|p| p.to_string_lossy().to_ascii_lowercase())
            .collect();
        assert!(lower
            .iter()
            .any(|p| p.contains("program files") && p.ends_with("llvm")));
        assert!(lower.iter().any(|p| p.ends_with(r"c:\llvm")));
        assert!(lower
            .iter()
            .any(|p| p.contains("localappdata") || p.contains("appdata")));
    }

    #[test]
    fn linux_standard_prefixes_cover_distro_and_custom_roots() {
        let prefixes = standard_prefixes_for(OsFamily::Linux);
        assert!(prefixes.iter().any(|p| p == Path::new("/usr")));
        assert!(prefixes
            .iter()
            .any(|p| p == Path::new("/usr/local/opt/llvm")));
        assert!(prefixes.iter().any(|p| p == Path::new("/opt/llvm")));
    }

    #[test]
    fn mac_standard_prefixes_cover_homebrew_and_macports() {
        let prefixes = standard_prefixes_for(OsFamily::MacOs);
        assert!(prefixes
            .iter()
            .any(|p| p == Path::new("/opt/homebrew/opt/llvm")));
        assert!(prefixes
            .iter()
            .any(|p| p == Path::new("/usr/local/opt/llvm")));
        assert!(prefixes.iter().any(|p| p == Path::new("/opt/local")));
    }

    #[test]
    fn dedupe_paths_is_stable_and_platform_aware() {
        let paths = vec![
            PathBuf::from("/opt/llvm"),
            PathBuf::from("/opt/llvm/"),
            PathBuf::from("/usr"),
        ];
        let deduped = dedupe_paths(paths);
        assert_eq!(deduped.len(), 2);
        assert_eq!(deduped[0], PathBuf::from("/opt/llvm"));
        assert_eq!(deduped[1], PathBuf::from("/usr"));
    }

    #[test]
    fn dedupe_paths_is_case_insensitive_on_windows() {
        let deduped = dedupe_paths(vec![PathBuf::from(r"C:\LLVM"), PathBuf::from(r"c:\llvm")]);
        if cfg!(windows) {
            assert_eq!(deduped.len(), 1);
        } else {
            assert_eq!(deduped.len(), 2);
        }
    }

    #[test]
    fn default_root_lives_under_dot_cls() {
        let root = default_install_root();
        assert!(root.ends_with(Path::new(".cls").join("toolchains")));
    }

    #[cfg(windows)]
    #[test]
    fn known_prefixes_include_chocolatey_and_scoop() {
        let lower: Vec<String> = known_prefixes()
            .iter()
            .map(|p| p.to_string_lossy().to_ascii_lowercase())
            .collect();
        assert!(lower.iter().any(|p| p.contains("chocolatey")));
        assert!(lower.iter().any(|p| p.contains("scoop")));
    }
}
