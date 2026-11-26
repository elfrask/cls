//! LLVM discovery and SDK installation for the CLS native (AOT) toolchain.
//!
//! The crate deliberately has no dependency on `cls-core` or on any other CLS
//! crate: it is a small, standalone utility that can be embedded in `clx`,
//! `cls-aot` or a CI script.
//!
//! Two different things are detected:
//!
//! * a **toolchain** (`clang`, `lld-link`, `llvm-dwarfdump`, ...), which is what
//!   the official Windows LLVM installer ships;
//! * an **SDK** (`llvm-config`, full C++ headers and linkable LLVM libraries),
//!   which is what `llvm-sys`/`inkwell` need to build.
//!
//! [`probe()`] reports both, plus actionable suggestions when only one of them
//! is present. [`install()`] can download and unpack an official LLVM release
//! into `~/.cls/toolchains/llvm-<version>/`.

#![forbid(unsafe_code)]

mod detect;
mod install;
mod platform;

use std::fmt;
use std::io;
use std::path::PathBuf;

pub use detect::{
    find_tool, inkwell_ready, llvm_sys_env_var, missing_components, normalize_version,
    parse_clang_version, parse_llvm_config_version, probe, probe_prefix, sdk_ready,
    toolchain_ready, DetectionSource, LlvmInstallation, LlvmProbe,
};
pub use install::{
    install, install_with_plan, plan_from_assets, plan_install, ArchiveKind, InstallPlan,
    InstallRecord, InstallRequest, ReleaseAsset, DEFAULT_ASSET_HINT, GITHUB_REPO, RELEASES_PAGE,
};
pub use platform::{
    current_arch, current_os, dedupe_paths, default_install_root, path_dirs, OsFamily,
};

/// Version recommended by the AOT-3 plan (LLVM 23.1.6 + inkwell 0.11.0).
///
/// GitHub publishes `clang+llvm-23.1.6-x86_64-pc-windows-msvc.tar.xz` and
/// `LLVM-23.1.6-Linux-X64.tar.xz`, both of which are full SDK archives.
/// macOS 23.1.6 has no prebuilt archive; Homebrew `llvm@23` is the expected
/// route there.
pub const RECOMMENDED_LLVM_VERSION: &str = "23.1.6";

/// Errors returned by detection (rarely) and installation.
#[derive(Debug)]
pub enum ToolchainError {
    /// The requested OS/architecture is not one of the supported LLVM hosts.
    UnsupportedPlatform { os: String, arch: String },
    /// The version is not a full LLVM release version (for example `23.1.6`).
    InvalidVersion { version: String, reason: String },
    /// The request contains an invalid field (empty destination, bad asset...).
    InvalidRequest { message: String },
    /// GitHub has no release with the requested tag.
    ReleaseNotFound { tag: String },
    /// The release exists but has no binary asset matching OS/arch.
    NoSuitableAsset {
        version: String,
        os: String,
        arch: String,
        hint: String,
    },
    /// Non-success HTTP response.
    Http {
        status: u16,
        url: String,
        body: String,
    },
    /// Transport/TLS/DNS error.
    Network { url: String, message: String },
    /// Filesystem error with the path that caused it.
    Io { path: PathBuf, source: io::Error },
    /// JSON parse/serialize error with the offending path.
    Json {
        path: PathBuf,
        source: serde_json::Error,
    },
    /// A published checksum does not match the downloaded archive.
    ChecksumMismatch {
        asset: String,
        expected: String,
        actual: String,
    },
    /// A checksum asset exists but has no usable entry for the selected asset.
    ChecksumUnavailable { asset: String, source: String },
    /// The destination already exists and `yes` was not set.
    DestinationExists { path: PathBuf, hint: String },
    /// `install`/`install_with_plan` was called with `dry_run = true`.
    ///
    /// The plan is returned so a CLI can print it without downloading anything.
    DryRun { plan: Box<InstallPlan> },
    /// Extraction or post-install probing failed.
    InstallFailed { message: String },
    /// The prefix could not be detected after installation.
    ProbeFailed { path: PathBuf },
}

impl fmt::Display for ToolchainError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedPlatform { os, arch } => write!(
                f,
                "unsupported platform '{arch}' on '{os}'; supported hosts are Windows, Linux and macOS"
            ),
            Self::InvalidVersion { version, reason } => {
                write!(f, "invalid LLVM version '{version}': {reason}")
            }
            Self::InvalidRequest { message } => write!(f, "invalid install request: {message}"),
            Self::ReleaseNotFound { tag } => write!(
                f,
                "GitHub release '{tag}' was not found in llvm/llvm-project (check {RELEASES_PAGE})"
            ),
            Self::NoSuitableAsset {
                version,
                os,
                arch,
                hint,
            } => write!(
                f,
                "no suitable prebuilt LLVM {version} asset for {os}/{arch}. {hint}"
            ),
            Self::Http { status, url, body } => {
                write!(f, "HTTP {status} for {url}")?;
                if !body.is_empty() {
                    write!(f, ": {body}")?;
                }
                Ok(())
            }
            Self::Network { url, message } => write!(f, "network error for {url}: {message}"),
            Self::Io { path, source } => write!(f, "I/O error at {}: {source}", path.display()),
            Self::Json { path, source } => {
                write!(f, "JSON error at {}: {source}", path.display())
            }
            Self::ChecksumMismatch {
                asset,
                expected,
                actual,
            } => write!(
                f,
                "SHA256 mismatch for {asset}: expected {expected}, got {actual}; archive deleted"
            ),
            Self::ChecksumUnavailable { asset, source } => write!(
                f,
                "checksum data from {source} has no usable SHA256 for {asset}; refusing to install unverified"
            ),
            Self::DestinationExists { path, hint } => write!(
                f,
                "destination {} already exists; {hint}",
                path.display()
            ),
            Self::DryRun { plan } => write!(
                f,
                "dry run: would install {} from {} into {}",
                plan.asset,
                plan.url,
                plan.dest.display()
            ),
            Self::InstallFailed { message } => write!(f, "LLVM installation failed: {message}"),
            Self::ProbeFailed { path } => write!(
                f,
                "installation finished but no LLVM tools were detected at {}",
                path.display()
            ),
        }
    }
}

impl std::error::Error for ToolchainError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            Self::Json { source, .. } => Some(source),
            _ => None,
        }
    }
}

pub(crate) fn io_error(path: impl Into<PathBuf>, source: io::Error) -> ToolchainError {
    ToolchainError::Io {
        path: path.into(),
        source,
    }
}

pub(crate) fn json_error(path: impl Into<PathBuf>, source: serde_json::Error) -> ToolchainError {
    ToolchainError::Json {
        path: path.into(),
        source,
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static NEXT_ID: AtomicU64 = AtomicU64::new(0);

    /// Small self-cleaning temporary directory, implemented with `std` only so
    /// the tests do not need another dependency.
    pub struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        pub fn new(label: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "cls-toolchain-test-{}-{nanos}-{id}-{label}",
                std::process::id()
            ));
            fs::create_dir_all(&path).expect("create temp dir");
            Self { path }
        }

        pub fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    pub fn write_file(path: &Path, contents: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent dir");
        }
        fs::write(path, contents).expect("write test file");
    }
}
