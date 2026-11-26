//! Planning and installation of official LLVM SDK archives.
//!
//! `plan_install` only queries the GitHub Releases API. `install` downloads,
//! verifies, extracts and probes the result. With `dry_run = true` nothing is
//! downloaded: `install`/`install_with_plan` return [`ToolchainError::DryRun`]
//! carrying the plan.

use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::detect::{
    llvm_sys_env_var, normalize_version, probe_prefix, sdk_ready, toolchain_ready,
};
use crate::platform::{self, default_install_root};
use crate::{io_error, json_error, ToolchainError, RECOMMENDED_LLVM_VERSION};

pub const GITHUB_REPO: &str = "llvm/llvm-project";
pub const RELEASES_PAGE: &str = "https://github.com/llvm/llvm-project/releases";
pub const DEFAULT_ASSET_HINT: &str =
    "Use an official `clang+llvm-<version>-<arch>-<os>.tar.xz` archive, \
or install a distro/Homebrew LLVM SDK and point LLVM_SYS_<version>_PREFIX at it.";

const USER_AGENT: &str = concat!("cls-toolchain/", env!("CARGO_PKG_VERSION"));
const DEFAULT_READ_TIMEOUT_SECS: u64 = 120;

/// Supported archive/installer kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArchiveKind {
    TarXz,
    TarGz,
    Zip,
    /// Windows NSIS `.exe` installer (toolchain only, not a development SDK).
    NsisExe,
}

impl ArchiveKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::TarXz => "tar.xz",
            Self::TarGz => "tar.gz",
            Self::Zip => "zip",
            Self::NsisExe => "NSIS .exe",
        }
    }

    pub fn is_archive(self) -> bool {
        !matches!(self, Self::NsisExe)
    }
}

/// Request for `clx setup llvm`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstallRequest {
    pub version: String,
    pub os: String,
    pub arch: String,
    pub dest_root: PathBuf,
    pub dry_run: bool,
    pub yes: bool,
}

impl InstallRequest {
    /// Builds a request for the current host, installing under
    /// `~/.cls/toolchains`.
    pub fn new(version: impl Into<String>) -> Self {
        Self {
            version: version.into(),
            os: platform::current_os(),
            arch: platform::current_arch(),
            dest_root: default_install_root(),
            dry_run: false,
            yes: false,
        }
    }

    /// Request for the version pinned by the AOT-3 plan (LLVM 23.1.6).
    pub fn recommended() -> Self {
        Self::new(RECOMMENDED_LLVM_VERSION)
    }

    pub fn with_dry_run(mut self, dry_run: bool) -> Self {
        self.dry_run = dry_run;
        self
    }

    pub fn with_yes(mut self, yes: bool) -> Self {
        self.yes = yes;
        self
    }

    pub fn with_dest_root(mut self, dest_root: impl Into<PathBuf>) -> Self {
        self.dest_root = dest_root.into();
        self
    }
}

impl Default for InstallRequest {
    fn default() -> Self {
        Self::recommended()
    }
}

/// A concrete plan produced by [`plan_install`] or [`plan_from_assets`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstallPlan {
    pub url: String,
    pub asset: String,
    pub dest: PathBuf,
    pub kind: ArchiveKind,
    pub notes: Vec<String>,
    pub version: String,
    pub release_tag: String,
    pub size: Option<u64>,
    /// Checksum asset (`.sha256` or `checksums.txt`) when the release has one.
    pub sha256_url: Option<String>,
}

impl InstallPlan {
    /// Directory where the downloaded archive is kept:
    /// `<dest>/download/`.
    pub fn download_dir(&self) -> PathBuf {
        self.dest.join("download")
    }
}

/// Minimal shape of a GitHub release asset.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReleaseAsset {
    pub name: String,
    pub browser_download_url: String,
    #[serde(default)]
    pub size: u64,
}

/// Metadata written to `<dest>/install.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstallRecord {
    pub version: String,
    pub asset: String,
    pub url: String,
    pub kind: ArchiveKind,
    pub sha256: String,
    pub expected_sha256: Option<String>,
    pub sha256_verified: bool,
    pub size_bytes: u64,
    pub installed_at: String,
    pub installed_unix: u64,
    pub prefix: PathBuf,
    pub sdk_ready: bool,
    pub toolchain_ready: bool,
    pub notes: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct GithubRelease {
    tag_name: String,
    assets: Vec<ReleaseAsset>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ArchClass {
    X86_64,
    Aarch64,
    X86,
    Armv7,
}

struct ValidatedRequest {
    version: String,
    os: &'static str,
    arch: ArchClass,
}

/// Queries the GitHub Releases API and selects a suitable binary asset.
pub fn plan_install(req: &InstallRequest) -> Result<InstallPlan, ToolchainError> {
    let validated = validate_request(req)?;
    let tag = format!("llvmorg-{}", validated.version);
    let api_url = format!("https://api.github.com/repos/{GITHUB_REPO}/releases/tags/{tag}");
    let agent = http_agent();

    let mut request = agent
        .get(&api_url)
        .set("User-Agent", USER_AGENT)
        .set("Accept", "application/vnd.github+json")
        .set("X-GitHub-Api-Version", "2022-11-28");
    if let Some(token) = github_token() {
        request = request.set("Authorization", &format!("Bearer {token}"));
    }

    let response = match request.call() {
        Ok(response) => response,
        Err(ureq::Error::Status(404, _)) => {
            return Err(ToolchainError::ReleaseNotFound { tag });
        }
        Err(error) => return Err(map_http_error(error, &api_url)),
    };

    let body = response
        .into_string()
        .map_err(|error| ToolchainError::Network {
            url: api_url.clone(),
            message: error.to_string(),
        })?;
    let release: GithubRelease = serde_json::from_str(&body)
        .map_err(|error| json_error(PathBuf::from("<github-release-json>"), error))?;

    let mut plan = plan_from_assets(req, &release.assets)?;
    if release.tag_name != plan.release_tag {
        plan.notes.push(format!(
            "GitHub returned tag '{}' for requested tag '{}'",
            release.tag_name, plan.release_tag
        ));
    }
    Ok(plan)
}

/// Pure asset selection, exposed for offline planning and tests.
pub fn plan_from_assets(
    req: &InstallRequest,
    assets: &[ReleaseAsset],
) -> Result<InstallPlan, ToolchainError> {
    let validated = validate_request(req)?;
    let tag = format!("llvmorg-{}", validated.version);
    let dest = req.dest_root.join(format!("llvm-{}", validated.version));

    let mut ranked: Vec<RankedAsset<'_>> = Vec::new();
    for asset in assets {
        let Some(kind) = classify_asset(&asset.name) else {
            continue;
        };
        if kind == ArchiveKind::NsisExe && validated.os != "windows" {
            continue;
        }
        let lower = asset.name.to_ascii_lowercase();
        if asset_os(&lower) != Some(validated.os) {
            continue;
        }
        let Some(arch_score) = asset_arch_score(&lower, validated.arch) else {
            continue;
        };
        let score = asset_score(&lower, validated.os, kind, arch_score);
        ranked.push(RankedAsset { asset, kind, score });
    }

    ranked.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| b.asset.size.cmp(&a.asset.size))
            .then_with(|| a.asset.name.cmp(&b.asset.name))
    });
    let Some(best) = ranked.first() else {
        return Err(ToolchainError::NoSuitableAsset {
            version: validated.version.clone(),
            os: validated.os.to_owned(),
            arch: req.arch.clone(),
            hint: no_asset_hint(&validated, &req.arch),
        });
    };

    let mut notes = vec![
        format!("Install prefix: {}", dest.display()),
        format!("Download cache: {}", dest.join("download").display()),
        format!("Release: {} ({RELEASES_PAGE}/tag/{tag})", tag),
    ];
    match best.kind {
        ArchiveKind::NsisExe => {
            notes.push(
                "Windows NSIS installer: requires administrator privileges; run silently with /S."
                    .to_owned(),
            );
            notes.push(
                "The official LLVM Windows .exe installer is toolchain-only: it ships clang/lld but \
                 not llvm-config, full headers or static LLVM libraries. inkwell/llvm-sys will not build \
                 with it; prefer the clang+llvm Windows .tar.xz SDK archive when available."
                    .to_owned(),
            );
        }
        ArchiveKind::Zip => notes.push(
            "ZIP extraction uses tar, PowerShell Expand-Archive (Windows) or unzip (Unix); \
             prefer .tar.xz when available."
                .to_owned(),
        ),
        ArchiveKind::TarXz | ArchiveKind::TarGz => notes.push(
            "Archive is extracted with the system tar (on Windows, %SystemRoot%\\System32\\tar.exe / bsdtar); \
             the install step verifies bin/lib/include and records sdk_ready in install.json."
                .to_owned(),
        ),
    }

    let sha256_url = checksum_url_for(assets, &best.asset.name);
    if let Some(url) = &sha256_url {
        notes.push(format!("SHA256 will be verified using {url}"));
    } else {
        notes.push(
            "No .sha256/checksums asset was published with this release; the archive SHA256 will be \
             computed and recorded in install.json but cannot be compared with an official value."
                .to_owned(),
        );
    }
    if req.dry_run {
        notes.push("Dry run: nothing will be downloaded or installed.".to_owned());
    }

    Ok(InstallPlan {
        url: best.asset.browser_download_url.clone(),
        asset: best.asset.name.clone(),
        dest,
        kind: best.kind,
        notes,
        version: validated.version,
        release_tag: tag,
        size: (best.asset.size > 0).then_some(best.asset.size),
        sha256_url,
    })
}

/// Downloads, verifies and installs an LLVM SDK/installer.
///
/// With `dry_run = true` this still needs the network to produce the plan, but
/// `install_with_plan` can be used with a precomputed plan for fully offline
/// previews.
pub fn install(req: &InstallRequest) -> Result<crate::LlvmInstallation, ToolchainError> {
    let plan = plan_install(req)?;
    install_with_plan(req, &plan)
}

/// Executes a previously computed plan.
///
/// This is the only install entry point that tests exercise (with
/// `dry_run = true` or with an existing destination), so no test downloads.
pub fn install_with_plan(
    req: &InstallRequest,
    plan: &InstallPlan,
) -> Result<crate::LlvmInstallation, ToolchainError> {
    if req.dry_run {
        return Err(ToolchainError::DryRun {
            plan: Box::new(plan.clone()),
        });
    }

    validate_asset_name(&plan.asset)?;
    if plan.kind == ArchiveKind::NsisExe && !cfg!(windows) {
        return Err(ToolchainError::InvalidRequest {
            message: "the NSIS .exe installer can only be used on Windows".to_owned(),
        });
    }
    if !req.yes && is_existing_installation(&plan.dest) {
        return Err(ToolchainError::DestinationExists {
            path: plan.dest.clone(),
            hint: "pass --yes to reinstall or remove the directory first".to_owned(),
        });
    }

    fs::create_dir_all(&plan.dest).map_err(|error| io_error(&plan.dest, error))?;
    let download_dir = plan.download_dir();
    fs::create_dir_all(&download_dir).map_err(|error| io_error(&download_dir, error))?;
    let archive_path = download_dir.join(&plan.asset);

    let agent = http_agent();
    let (actual_sha256, size_bytes) = download_asset(&agent, &plan.url, &archive_path)?;
    let mut notes = plan.notes.clone();

    let expected_sha256 = match &plan.sha256_url {
        Some(url) => {
            let text = fetch_text(&agent, url)?;
            match parse_checksum(&text, &plan.asset) {
                Some(hash) => Some(hash),
                None => {
                    let _ = fs::remove_file(&archive_path);
                    return Err(ToolchainError::ChecksumUnavailable {
                        asset: plan.asset.clone(),
                        source: url.clone(),
                    });
                }
            }
        }
        None => None,
    };
    if let Some(expected) = &expected_sha256 {
        if !expected.eq_ignore_ascii_case(&actual_sha256) {
            let _ = fs::remove_file(&archive_path);
            return Err(ToolchainError::ChecksumMismatch {
                asset: plan.asset.clone(),
                expected: expected.clone(),
                actual: actual_sha256,
            });
        }
    } else {
        notes.push(format!(
            "No official SHA256 value was available; computed {} for {}",
            actual_sha256, plan.asset
        ));
    }
    let sha256_verified = expected_sha256.is_some();

    match plan.kind {
        ArchiveKind::NsisExe => run_nsis_installer(&archive_path, &plan.dest)?,
        ArchiveKind::TarXz | ArchiveKind::TarGz | ArchiveKind::Zip => {
            let staging = plan
                .dest
                .join(format!(".extract-{}-{}", std::process::id(), now_unix()));
            fs::create_dir_all(&staging).map_err(|error| io_error(&staging, error))?;
            let extraction = (|| -> Result<(), ToolchainError> {
                extract_archive(&archive_path, &staging, plan.kind)?;
                let root = find_extract_root(&staging);
                install_extracted(&root, &plan.dest)?;
                fs::remove_dir_all(&staging).map_err(|error| io_error(&staging, error))?;
                Ok(())
            })();
            if let Err(error) = extraction {
                let _ = fs::remove_dir_all(&staging);
                return Err(error);
            }
        }
    }

    let installation = probe_prefix(&plan.dest).ok_or_else(|| ToolchainError::ProbeFailed {
        path: plan.dest.clone(),
    })?;

    let now = now_unix();
    let record = InstallRecord {
        version: plan.version.clone(),
        asset: plan.asset.clone(),
        url: plan.url.clone(),
        kind: plan.kind,
        sha256: actual_sha256,
        expected_sha256,
        sha256_verified,
        size_bytes,
        installed_at: format_utc_timestamp(now),
        installed_unix: now,
        prefix: installation.prefix.clone(),
        sdk_ready: sdk_ready(&installation),
        toolchain_ready: toolchain_ready(&installation),
        notes,
    };
    write_install_record(&plan.dest, &record)?;

    Ok(installation)
}

#[derive(Debug)]
struct RankedAsset<'a> {
    asset: &'a ReleaseAsset,
    kind: ArchiveKind,
    score: i64,
}

fn validate_request(req: &InstallRequest) -> Result<ValidatedRequest, ToolchainError> {
    if req.dest_root.as_os_str().is_empty() {
        return Err(ToolchainError::InvalidRequest {
            message: "destination root is empty".to_owned(),
        });
    }
    let version =
        normalize_version(&req.version).ok_or_else(|| ToolchainError::InvalidVersion {
            version: req.version.clone(),
            reason: "expected a numeric `major.minor.patch` version such as 23.1.6".to_owned(),
        })?;
    if version.split('.').count() != 3 {
        return Err(ToolchainError::InvalidVersion {
            version: req.version.clone(),
            reason: "LLVM release tags are full `major.minor.patch` versions (for example 23.1.6)"
                .to_owned(),
        });
    }
    let os = normalize_os(&req.os).ok_or_else(|| ToolchainError::UnsupportedPlatform {
        os: req.os.clone(),
        arch: req.arch.clone(),
    })?;
    let arch = normalize_arch(&req.arch).ok_or_else(|| ToolchainError::UnsupportedPlatform {
        os: req.os.clone(),
        arch: req.arch.clone(),
    })?;
    Ok(ValidatedRequest { version, os, arch })
}

fn normalize_os(value: &str) -> Option<&'static str> {
    match value.trim().to_ascii_lowercase().as_str() {
        "windows" | "win" | "win32" | "win64" => Some("windows"),
        "linux" | "gnu" => Some("linux"),
        "macos" | "mac" | "osx" | "darwin" => Some("macos"),
        _ => None,
    }
}

fn normalize_arch(value: &str) -> Option<ArchClass> {
    match value.trim().to_ascii_lowercase().as_str() {
        "x86_64" | "x86-64" | "amd64" | "x64" => Some(ArchClass::X86_64),
        "aarch64" | "arm64" => Some(ArchClass::Aarch64),
        "x86" | "i686" | "i386" | "win32" => Some(ArchClass::X86),
        "armv7" | "armv7a" | "arm" => Some(ArchClass::Armv7),
        _ => None,
    }
}

fn classify_asset(name: &str) -> Option<ArchiveKind> {
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".sha256")
        || lower.ends_with(".sha256sum")
        || lower.ends_with(".sig")
        || lower.ends_with(".asc")
        || lower.ends_with(".json")
        || lower.ends_with(".txt")
    {
        return None;
    }
    if lower.contains(".src.")
        || lower.starts_with("llvm-project-")
        || lower.contains("doxygen")
        || lower.contains("man_pages")
    {
        return None;
    }
    if lower.ends_with(".tar.xz") {
        Some(ArchiveKind::TarXz)
    } else if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") {
        Some(ArchiveKind::TarGz)
    } else if lower.ends_with(".zip") {
        Some(ArchiveKind::Zip)
    } else if lower.ends_with(".exe") {
        Some(ArchiveKind::NsisExe)
    } else {
        None
    }
}

fn asset_os(lower: &str) -> Option<&'static str> {
    if lower.contains("windows")
        || lower.contains("win64")
        || lower.contains("win32")
        || lower.contains("woa64")
        || lower.contains("msvc")
    {
        Some("windows")
    } else if lower.contains("macos")
        || lower.contains("darwin")
        || lower.contains("apple")
        || lower.contains("osx")
    {
        Some("macos")
    } else if lower.contains("linux")
        || lower.contains("ubuntu")
        || lower.contains("rhel")
        || lower.contains("debian")
        || lower.contains("gnu")
    {
        Some("linux")
    } else {
        None
    }
}

fn asset_arch(lower: &str) -> Option<ArchClass> {
    if lower.contains("aarch64") || lower.contains("arm64") || lower.contains("woa64") {
        Some(ArchClass::Aarch64)
    } else if lower.contains("x86_64")
        || lower.contains("x86-64")
        || lower.contains("amd64")
        || lower.contains("x64")
        || lower.contains("win64")
    {
        Some(ArchClass::X86_64)
    } else if lower.contains("armv7") {
        Some(ArchClass::Armv7)
    } else if lower.contains("i686")
        || lower.contains("i386")
        || lower.contains("win32")
        || lower.contains("x86")
    {
        Some(ArchClass::X86)
    } else {
        None
    }
}

fn asset_arch_score(lower: &str, requested: ArchClass) -> Option<i64> {
    match asset_arch(lower) {
        // Generic archives (no architecture token) are accepted as a fallback.
        None => Some(5),
        Some(arch) if arch == requested => Some(30),
        Some(_) => None,
    }
}

fn asset_score(lower: &str, os: &str, kind: ArchiveKind, arch_score: i64) -> i64 {
    let mut score = arch_score;
    if lower.starts_with("clang+llvm-") {
        score += 100;
    } else if lower.starts_with("llvm-") {
        score += 10;
    }
    score += match kind {
        ArchiveKind::TarXz => 50,
        ArchiveKind::TarGz => 40,
        ArchiveKind::Zip => 30,
        ArchiveKind::NsisExe => 5,
    };
    if os == "windows" && lower.contains("msvc") {
        score += 5;
    }
    if os == "linux" && (lower.contains("ubuntu") || lower.contains("gnu")) {
        score += 5;
    }
    if os == "macos" && lower.contains("apple") {
        score += 5;
    }
    score
}

fn checksum_url_for(assets: &[ReleaseAsset], asset_name: &str) -> Option<String> {
    let target = asset_name.to_ascii_lowercase();
    let per_asset = format!("{target}.sha256");
    let per_asset_sum = format!("{target}.sha256sum");
    for asset in assets {
        let lower = asset.name.to_ascii_lowercase();
        if lower == per_asset || lower == per_asset_sum {
            return Some(asset.browser_download_url.clone());
        }
    }
    assets
        .iter()
        .find(|asset| {
            let lower = asset.name.to_ascii_lowercase();
            lower.contains("checksum")
                && (lower.ends_with(".txt")
                    || lower.ends_with(".sha256")
                    || lower.ends_with(".sha256sum"))
        })
        .map(|asset| asset.browser_download_url.clone())
}

fn no_asset_hint(validated: &ValidatedRequest, requested_arch: &str) -> String {
    let major = validated.version.split('.').next().unwrap_or("23");
    let env = llvm_sys_env_var(&validated.version)
        .unwrap_or_else(|| "LLVM_SYS_<major><minor>_PREFIX".to_owned());
    let platform_hint = match validated.os {
        "windows" => {
            "Look for `clang+llvm-<version>-x86_64-pc-windows-msvc.tar.xz` in the release; \
             the .exe installer does not contain the SDK."
                .to_owned()
        }
        "linux" => format!(
            "Install the distro SDK (`llvm-{major}-dev`, `clang-{major}`, `lld-{major}`) \
             or build LLVM from source."
        ),
        "macos" => format!("Use Homebrew (`brew install llvm@{major}`) or build LLVM from source."),
        _ => "Install a full LLVM SDK from your package manager.".to_owned(),
    };
    format!(
        "No prebuilt asset matches {os}/{arch} in llvmorg-{version}. See {RELEASES_PAGE}. {platform_hint} \
         Alternatively install an SDK manually and set {env} to its prefix. {DEFAULT_ASSET_HINT}",
        os = validated.os,
        arch = requested_arch,
        version = validated.version,
    )
}

fn http_agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(30))
        .timeout_read(Duration::from_secs(DEFAULT_READ_TIMEOUT_SECS))
        .redirects(10)
        .build()
}

fn github_token() -> Option<String> {
    ["GITHUB_TOKEN", "GH_TOKEN"]
        .iter()
        .find_map(|name| std::env::var(name).ok())
        .map(|token| token.trim().to_owned())
        .filter(|token| !token.is_empty())
}

fn map_http_error(error: ureq::Error, url: &str) -> ToolchainError {
    match error {
        ureq::Error::Status(status, response) => {
            let body = response.into_string().unwrap_or_default();
            ToolchainError::Http {
                status,
                url: url.to_owned(),
                body: truncate(&body, 500),
            }
        }
        other => ToolchainError::Network {
            url: url.to_owned(),
            message: other.to_string(),
        },
    }
}

fn truncate(value: &str, max_chars: usize) -> String {
    let mut out: String = value.chars().take(max_chars).collect();
    if value.chars().count() > max_chars {
        out.push_str("...");
    }
    out
}

fn validate_asset_name(asset: &str) -> Result<(), ToolchainError> {
    let path = Path::new(asset);
    if asset.is_empty()
        || path.components().count() != 1
        || path.file_name().is_none()
        || asset.contains('/')
        || asset.contains('\\')
    {
        return Err(ToolchainError::InvalidRequest {
            message: format!("unsafe asset name '{asset}'"),
        });
    }
    Ok(())
}

fn fetch_text(agent: &ureq::Agent, url: &str) -> Result<String, ToolchainError> {
    let response = agent
        .get(url)
        .set("User-Agent", USER_AGENT)
        .call()
        .map_err(|error| map_http_error(error, url))?;
    response
        .into_string()
        .map_err(|error| ToolchainError::Network {
            url: url.to_owned(),
            message: error.to_string(),
        })
}

fn download_asset(
    agent: &ureq::Agent,
    url: &str,
    destination: &Path,
) -> Result<(String, u64), ToolchainError> {
    let response = agent
        .get(url)
        .set("User-Agent", USER_AGENT)
        .call()
        .map_err(|error| map_http_error(error, url))?;
    let mut reader = response.into_reader();

    let mut part_name: OsString = destination
        .file_name()
        .map(OsString::from)
        .unwrap_or_else(|| OsString::from("llvm-download"));
    part_name.push(".part");
    let part_path = destination.with_file_name(part_name);
    let mut file = File::create(&part_path).map_err(|error| io_error(&part_path, error))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 128 * 1024];
    let mut total = 0_u64;

    loop {
        let read = reader
            .read(&mut buffer)
            .map_err(|error| ToolchainError::Network {
                url: url.to_owned(),
                message: error.to_string(),
            })?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        if let Err(error) = file.write_all(&buffer[..read]) {
            drop(file);
            let _ = fs::remove_file(&part_path);
            return Err(io_error(&part_path, error));
        }
        total += read as u64;
    }
    if let Err(error) = file.flush() {
        drop(file);
        let _ = fs::remove_file(&part_path);
        return Err(io_error(&part_path, error));
    }
    drop(file);

    if destination.exists() {
        fs::remove_file(destination).map_err(|error| io_error(destination, error))?;
    }
    if let Err(error) = fs::rename(&part_path, destination) {
        let _ = fs::remove_file(&part_path);
        return Err(io_error(destination, error));
    }
    Ok((hex(&hasher.finalize()), total))
}

fn is_existing_installation(destination: &Path) -> bool {
    destination.join("install.json").is_file()
        || destination.join("bin").is_dir()
        || destination.join("lib").is_dir()
        || destination.join("include").is_dir()
}
fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

fn parse_checksum(text: &str, asset_name: &str) -> Option<String> {
    let target = asset_name.to_ascii_lowercase();
    let mut hashes = Vec::new();
    for line in text.lines() {
        let lower = line.to_ascii_lowercase();
        let mut tokens = lower
            .split(|c: char| c.is_whitespace() || c == '*' || c == ':' || c == ',')
            .filter(|token| token.len() == 64 && token.chars().all(|c| c.is_ascii_hexdigit()));
        let hashes_in_line: Vec<&str> = tokens.by_ref().collect();
        if hashes_in_line.is_empty() {
            continue;
        }
        if lower.contains(&target) {
            return Some(hashes_in_line[0].to_owned());
        }
        hashes.push(hashes_in_line[0].to_owned());
    }
    (hashes.len() == 1).then(|| hashes.remove(0))
}

fn extract_archive(
    archive: &Path,
    staging: &Path,
    kind: ArchiveKind,
) -> Result<(), ToolchainError> {
    match kind {
        ArchiveKind::TarXz | ArchiveKind::TarGz => {
            run_tar(archive, staging).map_err(|message| ToolchainError::InstallFailed { message })
        }
        ArchiveKind::Zip => {
            let tar_error = match run_tar(archive, staging) {
                Ok(()) => return Ok(()),
                Err(error) => error,
            };
            #[cfg(windows)]
            let fallback = {
                let script = format!(
                    "Expand-Archive -LiteralPath '{}' -DestinationPath '{}' -Force",
                    powershell_quote(&archive.display().to_string()),
                    powershell_quote(&staging.display().to_string())
                );
                command_result(
                    Command::new("powershell").args([
                        "-NoProfile",
                        "-NonInteractive",
                        "-Command",
                        &script,
                    ]),
                    "PowerShell Expand-Archive",
                )
            };
            #[cfg(not(windows))]
            let fallback = command_result(
                Command::new("unzip")
                    .arg("-q")
                    .arg("-o")
                    .arg(archive)
                    .arg("-d")
                    .arg(staging),
                "unzip",
            );
            fallback.map_err(|message| ToolchainError::InstallFailed {
                message: format!(
                    "could not extract ZIP with tar ({tar_error}) or unzip ({message})"
                ),
            })
        }
        ArchiveKind::NsisExe => Err(ToolchainError::InstallFailed {
            message: "NSIS installers are executed, not extracted".to_owned(),
        }),
    }
}

fn tar_program() -> PathBuf {
    // On Windows, PATH may resolve to an MSYS2/Cygwin `tar`, which interprets
    // `C:\...` as a remote host ("Cannot connect to C: resolve failed").
    // Prefer the bundled bsdtar, which handles Windows paths and .tar.xz/.zip.
    #[cfg(windows)]
    {
        let candidate = std::env::var_os("SystemRoot")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
            .join("System32")
            .join("tar.exe");
        if candidate.is_file() {
            return candidate;
        }
    }
    PathBuf::from("tar")
}

fn run_tar(archive: &Path, staging: &Path) -> Result<(), String> {
    let program = tar_program();
    let description = format!("{} -xf", program.display());
    command_result(
        Command::new(&program)
            .arg("-xf")
            .arg(archive)
            .arg("-C")
            .arg(staging),
        &description,
    )
}

fn command_result(command: &mut Command, description: &str) -> Result<(), String> {
    let output = command
        .output()
        .map_err(|error| format!("{description}: could not spawn: {error}"))?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    Err(format!(
        "{description} failed ({}): {}{}",
        output.status,
        truncate(stderr.trim(), 1000),
        if stdout.trim().is_empty() {
            String::new()
        } else {
            format!(" / {}", truncate(stdout.trim(), 1000))
        }
    ))
}

#[cfg(windows)]
fn powershell_quote(value: &str) -> String {
    value.replace('\'', "''")
}

fn run_nsis_installer(archive: &Path, destination: &Path) -> Result<(), ToolchainError> {
    if !cfg!(windows) {
        return Err(ToolchainError::InvalidRequest {
            message: "the NSIS .exe installer can only be used on Windows".to_owned(),
        });
    }
    // NSIS requires /D to be the last argument and unquoted; Rust's Command
    // quotes it only when the path contains spaces.
    let directory = format!("/D={}", destination.display());
    let status = Command::new(archive)
        .arg("/S")
        .arg(directory)
        .status()
        .map_err(|error| io_error(archive, error))?;
    if !status.success() {
        return Err(ToolchainError::InstallFailed {
            message: format!(
                "NSIS installer {archive:?} exited with {status}; it probably needs administrator privileges"
            ),
        });
    }
    Ok(())
}

fn find_extract_root(staging: &Path) -> PathBuf {
    if looks_like_prefix(staging) {
        return staging.to_path_buf();
    }
    let mut candidates = Vec::new();
    if let Ok(entries) = fs::read_dir(staging) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() && looks_like_prefix(&path) {
                candidates.push(path);
            }
        }
    }
    if candidates.len() == 1 {
        return candidates.remove(0);
    }
    if candidates.is_empty() {
        // Some archives may have a single wrapper directory without a
        // conventional bin/lib/include layout; still descend into it.
        let mut dirs: Vec<PathBuf> = fs::read_dir(staging)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.is_dir())
            .collect();
        if dirs.len() == 1 {
            return dirs.remove(0);
        }
        return staging.to_path_buf();
    }
    candidates
        .into_iter()
        .find(|path| {
            path.join("bin").is_dir()
                && (path.join("lib").is_dir() || path.join("include").is_dir())
        })
        .unwrap_or_else(|| staging.to_path_buf())
}

fn looks_like_prefix(path: &Path) -> bool {
    path.join("bin").is_dir() || path.join("lib").is_dir() || path.join("include").is_dir()
}

fn install_extracted(source_root: &Path, destination: &Path) -> Result<(), ToolchainError> {
    fs::create_dir_all(destination).map_err(|error| io_error(destination, error))?;
    let entries = fs::read_dir(source_root).map_err(|error| io_error(source_root, error))?;
    for entry in entries {
        let entry = entry.map_err(|error| io_error(source_root, error))?;
        let name = entry.file_name();
        let name_text = name.to_string_lossy();
        if name_text == "download" || name_text == "install.json" {
            continue;
        }
        let from = entry.path();
        let to = destination.join(&name);
        if to.exists() {
            remove_any(&to)?;
        }
        move_path(&from, &to)?;
    }
    Ok(())
}

fn move_path(from: &Path, to: &Path) -> Result<(), ToolchainError> {
    match fs::rename(from, to) {
        Ok(()) => Ok(()),
        Err(_) => {
            copy_recursive(from, to)?;
            remove_any(from)
        }
    }
}

fn copy_recursive(from: &Path, to: &Path) -> Result<(), ToolchainError> {
    let metadata = fs::symlink_metadata(from).map_err(|error| io_error(from, error))?;
    if metadata.file_type().is_symlink() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let target = fs::read_link(from).map_err(|error| io_error(from, error))?;
            return symlink(target, to).map_err(|error| io_error(to, error));
        }
        #[cfg(not(unix))]
        {
            return fs::copy(from, to)
                .map(|_| ())
                .map_err(|error| io_error(to, error));
        }
    }
    if metadata.is_dir() {
        fs::create_dir_all(to).map_err(|error| io_error(to, error))?;
        let entries = fs::read_dir(from).map_err(|error| io_error(from, error))?;
        for entry in entries {
            let entry = entry.map_err(|error| io_error(from, error))?;
            copy_recursive(&entry.path(), &to.join(entry.file_name()))?;
        }
        Ok(())
    } else {
        if let Some(parent) = to.parent() {
            fs::create_dir_all(parent).map_err(|error| io_error(parent, error))?;
        }
        fs::copy(from, to)
            .map(|_| ())
            .map_err(|error| io_error(to, error))
    }
}

fn remove_any(path: &Path) -> Result<(), ToolchainError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => {
            fs::remove_dir_all(path).map_err(|error| io_error(path, error))
        }
        Ok(_) => fs::remove_file(path).map_err(|error| io_error(path, error)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(io_error(path, error)),
    }
}

fn write_install_record(prefix: &Path, record: &InstallRecord) -> Result<(), ToolchainError> {
    let path = prefix.join("install.json");
    let json = serde_json::to_string_pretty(record).map_err(|error| json_error(&path, error))?;
    fs::write(&path, json).map_err(|error| io_error(&path, error))
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn format_utc_timestamp(unix: u64) -> String {
    let seconds = unix as i64;
    let days = seconds.div_euclid(86_400);
    let seconds_of_day = seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let hour = seconds_of_day / 3_600;
    let minute = (seconds_of_day % 3_600) / 60;
    let second = seconds_of_day % 60;
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

// Howard Hinnant's civil_from_days, valid for the whole proleptic Gregorian
// calendar. Kept local so the crate does not need chrono/time.
fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let mut year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = if month_prime < 10 {
        month_prime + 3
    } else {
        month_prime - 9
    };
    if month <= 2 {
        year += 1;
    }
    (year, month as u32, day as u32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::TempDir;

    fn asset(name: &str) -> ReleaseAsset {
        ReleaseAsset {
            name: name.to_owned(),
            browser_download_url: format!("https://example.invalid/{name}"),
            size: 1_000,
        }
    }

    fn request(os: &str, arch: &str) -> InstallRequest {
        let mut request = InstallRequest::new("23.1.6");
        request.os = os.to_owned();
        request.arch = arch.to_owned();
        request.dest_root = PathBuf::from("cls-toolchain-plan-dest");
        request
    }

    #[test]
    fn recommended_request_uses_current_host() {
        let request = InstallRequest::recommended();
        assert_eq!(request.version, RECOMMENDED_LLVM_VERSION);
        assert_eq!(request.os, platform::current_os());
        assert_eq!(request.arch, platform::current_arch());
        assert!(request
            .dest_root
            .ends_with(Path::new(".cls").join("toolchains")));
        assert!(!request.dry_run);
        assert!(!request.yes);
    }

    #[test]
    fn selects_windows_sdk_archive_over_aarch64_and_linux() {
        let assets = vec![
            asset("clang+llvm-23.1.6-aarch64-pc-windows-msvc.tar.xz"),
            asset("clang+llvm-23.1.6-x86_64-pc-windows-msvc.tar.xz"),
            asset("LLVM-23.1.6-Linux-X64.tar.xz"),
            asset("llvm-23.1.6.src.tar.xz"),
            asset("llvm-23.1.6.src.tar.xz.sig"),
            asset("clang_doxygen-23.1.6.tar.xz"),
        ];
        let plan = plan_from_assets(&request("windows", "x86_64"), &assets).expect("plan");
        assert_eq!(
            plan.asset,
            "clang+llvm-23.1.6-x86_64-pc-windows-msvc.tar.xz"
        );
        assert_eq!(plan.kind, ArchiveKind::TarXz);
        assert_eq!(plan.version, "23.1.6");
        assert_eq!(plan.release_tag, "llvmorg-23.1.6");
        assert!(plan.dest.ends_with(Path::new("llvm-23.1.6")));
        assert!(plan
            .notes
            .iter()
            .any(|note| note.contains("Install prefix")));
    }

    #[test]
    fn selects_linux_x64_asset_from_new_naming_scheme() {
        let assets = vec![
            asset("LLVM-23.1.6-Linux-ARM64.tar.xz"),
            asset("LLVM-23.1.6-Linux-X64.tar.xz"),
            asset("clang+llvm-23.1.6-aarch64-pc-windows-msvc.tar.xz"),
        ];
        let plan = plan_from_assets(&request("linux", "x86_64"), &assets).expect("plan");
        assert_eq!(plan.asset, "LLVM-23.1.6-Linux-X64.tar.xz");
        assert_eq!(plan.kind, ArchiveKind::TarXz);
    }

    #[test]
    fn selects_macos_arm64_asset() {
        let mut req = request("macos", "aarch64");
        req.version = "20.1.8".to_owned();
        let assets = vec![
            asset("LLVM-20.1.8-macOS-ARM64.tar.xz"),
            asset("LLVM-20.1.8-Linux-ARM64.tar.xz"),
            asset("clang+llvm-20.1.8-aarch64-pc-windows-msvc.tar.xz"),
        ];
        let plan = plan_from_assets(&req, &assets).expect("plan");
        assert_eq!(plan.asset, "LLVM-20.1.8-macOS-ARM64.tar.xz");
    }

    #[test]
    fn windows_exe_is_used_as_last_resort_with_warnings() {
        let mut req = request("windows", "x86_64");
        req.version = "18.1.8".to_owned();
        let assets = vec![
            asset("LLVM-18.1.8-win64.exe"),
            asset("LLVM-18.1.8-win32.exe"),
            asset("clang-18.1.8.src.tar.xz"),
        ];
        let plan = plan_from_assets(&req, &assets).expect("plan");
        assert_eq!(plan.asset, "LLVM-18.1.8-win64.exe");
        assert_eq!(plan.kind, ArchiveKind::NsisExe);
        assert!(plan
            .notes
            .iter()
            .any(|note| note.to_ascii_lowercase().contains("administrator")));
        assert!(plan
            .notes
            .iter()
            .any(|note| note.contains("toolchain-only")));
    }

    #[test]
    fn windows_prefers_tar_xz_sdk_over_exe() {
        let mut req = request("windows", "x86_64");
        req.version = "18.1.8".to_owned();
        let assets = vec![
            asset("LLVM-18.1.8-win64.exe"),
            asset("clang+llvm-18.1.8-x86_64-pc-windows-msvc.tar.xz"),
        ];
        let plan = plan_from_assets(&req, &assets).expect("plan");
        assert_eq!(
            plan.asset,
            "clang+llvm-18.1.8-x86_64-pc-windows-msvc.tar.xz"
        );
        assert_eq!(plan.kind, ArchiveKind::TarXz);
    }

    #[test]
    fn detects_checksum_assets() {
        let mut req = request("windows", "x86_64");
        req.version = "18.1.8".to_owned();
        let assets = vec![
            asset("clang+llvm-18.1.8-x86_64-pc-windows-msvc.tar.xz"),
            asset("checksums.txt"),
        ];
        let plan = plan_from_assets(&req, &assets).expect("plan");
        assert_eq!(
            plan.sha256_url.as_deref(),
            Some("https://example.invalid/checksums.txt")
        );
    }

    #[test]
    fn missing_macos_x64_asset_reports_hint() {
        let mut req = request("macos", "x86_64");
        req.version = "20.1.8".to_owned();
        let assets = vec![
            asset("LLVM-20.1.8-macOS-ARM64.tar.xz"),
            asset("LLVM-20.1.8-win64.exe"),
        ];
        match plan_from_assets(&req, &assets) {
            Err(ToolchainError::NoSuitableAsset { hint, .. }) => {
                assert!(hint.contains("brew"));
                assert!(hint.contains("LLVM_SYS"));
            }
            other => panic!("expected NoSuitableAsset, got {other:?}"),
        }
    }

    #[test]
    fn source_only_release_has_no_asset() {
        let assets = vec![
            asset("llvm-project-23.1.6.src.tar.xz"),
            asset("clang-23.1.6.src.tar.xz"),
        ];
        assert!(matches!(
            plan_from_assets(&request("linux", "x86_64"), &assets),
            Err(ToolchainError::NoSuitableAsset { .. })
        ));
    }

    #[test]
    fn rejects_incomplete_version_and_unknown_platform() {
        let mut req = request("windows", "x86_64");
        req.version = "23.1".to_owned();
        assert!(matches!(
            plan_from_assets(
                &req,
                &[asset("clang+llvm-23.1.0-x86_64-pc-windows-msvc.tar.xz")]
            ),
            Err(ToolchainError::InvalidVersion { .. })
        ));

        let req = request("plan9", "x86_64");
        assert!(matches!(
            plan_from_assets(&req, &[]),
            Err(ToolchainError::UnsupportedPlatform { .. })
        ));

        let req = request("linux", "sparc64");
        assert!(matches!(
            plan_from_assets(&req, &[]),
            Err(ToolchainError::UnsupportedPlatform { .. })
        ));
    }

    #[test]
    fn dry_run_never_touches_disk() {
        let temp = TempDir::new("dry-run");
        let destination = temp.path().join("llvm-23.1.6");
        let plan = InstallPlan {
            url: "https://example.invalid/llvm.tar.xz".to_owned(),
            asset: "llvm.tar.xz".to_owned(),
            dest: destination.clone(),
            kind: ArchiveKind::TarXz,
            notes: vec!["test plan".to_owned()],
            version: "23.1.6".to_owned(),
            release_tag: "llvmorg-23.1.6".to_owned(),
            size: Some(10),
            sha256_url: None,
        };
        let mut req = InstallRequest::new("23.1.6");
        req.dest_root = temp.path().to_path_buf();
        req.dry_run = true;

        match install_with_plan(&req, &plan) {
            Err(ToolchainError::DryRun { plan }) => {
                assert_eq!(plan.asset, "llvm.tar.xz");
                assert_eq!(plan.dest, destination);
            }
            other => panic!("expected DryRun, got {other:?}"),
        }
        assert!(!destination.exists());
    }

    #[test]
    fn existing_destination_fails_before_downloading() {
        let temp = TempDir::new("existing");
        let destination = temp.path().join("llvm-23.1.6");
        fs::create_dir_all(destination.join("bin")).expect("create destination");
        let plan = InstallPlan {
            url: "https://example.invalid/llvm.tar.xz".to_owned(),
            asset: "llvm.tar.xz".to_owned(),
            dest: destination.clone(),
            kind: ArchiveKind::TarXz,
            notes: Vec::new(),
            version: "23.1.6".to_owned(),
            release_tag: "llvmorg-23.1.6".to_owned(),
            size: None,
            sha256_url: None,
        };
        let mut req = InstallRequest::new("23.1.6");
        req.dest_root = temp.path().to_path_buf();

        assert!(matches!(
            install_with_plan(&req, &plan),
            Err(ToolchainError::DestinationExists { .. })
        ));
        assert!(!destination.join("download").exists());
    }

    #[test]
    fn only_a_real_installation_blocks_retry() {
        let temp = TempDir::new("retry");
        let destination = temp.path().join("llvm-23.1.6");
        assert!(!is_existing_installation(&destination));
        fs::create_dir_all(destination.join("download")).expect("create download");
        assert!(!is_existing_installation(&destination));
        fs::create_dir_all(destination.join("bin")).expect("create bin");
        assert!(is_existing_installation(&destination));

        let other = temp.path().join("other");
        fs::create_dir_all(&other).expect("create other");
        fs::write(other.join("install.json"), "{}").expect("write install.json");
        assert!(is_existing_installation(&other));
    }

    #[test]
    fn parses_sha256_checksum_files() {
        let expected = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert_eq!(sha256_of(b"abc"), expected);
        assert_eq!(
            parse_checksum(
                &format!("{expected}  clang+llvm-23.1.6-x86_64-pc-windows-msvc.tar.xz\n"),
                "clang+llvm-23.1.6-x86_64-pc-windows-msvc.tar.xz"
            ),
            Some(expected.to_owned())
        );
        assert_eq!(
            parse_checksum(&format!("name.tar.xz: {expected}"), "name.tar.xz"),
            Some(expected.to_owned())
        );
        assert_eq!(
            parse_checksum(expected, "any.tar.xz"),
            Some(expected.to_owned())
        );
        assert_eq!(parse_checksum("no hashes here", "any.tar.xz"), None);
    }

    fn sha256_of(bytes: &[u8]) -> String {
        let mut hasher = Sha256::new();
        hasher.update(bytes);
        hex(&hasher.finalize())
    }

    #[test]
    fn formats_utc_dates_without_dependencies() {
        assert_eq!(format_utc_timestamp(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_utc_timestamp(1_704_164_645), "2024-01-02T03:04:05Z");
        assert_eq!(format_utc_timestamp(951_782_400), "2000-02-29T00:00:00Z");
    }

    #[cfg(windows)]
    #[test]
    fn prefers_windows_bsdtar_over_msys_tar_on_path() {
        let system_tar = Path::new(r"C:\Windows\System32\tar.exe");
        if system_tar.is_file() {
            assert_eq!(
                platform::path_key(&tar_program()),
                platform::path_key(system_tar)
            );
        } else {
            assert_eq!(tar_program(), PathBuf::from("tar"));
        }
    }
}
