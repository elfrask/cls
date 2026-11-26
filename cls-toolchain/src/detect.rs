//! LLVM discovery: environment variables, `PATH`, standard prefixes and
//! prefix probing.
//!
//! Detection is intentionally side-effect free (it never installs or writes
//! files) and distinguishes a *toolchain* from an *SDK*.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::platform;
use crate::RECOMMENDED_LLVM_VERSION;

const MIN_LLVM_MAJOR: u32 = 10;
const MAX_LLVM_MAJOR: u32 = 23;
const CONFIG_TIMEOUT: Duration = Duration::from_secs(2);
const TOOL_VERSION_TIMEOUT: Duration = Duration::from_secs(3);

/// Where an installation was discovered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DetectionSource {
    /// `LLVM_SYS_*_PREFIX`, `LLVM_HOME`, ...
    Env,
    /// Una instalación gestionada por `clx setup llvm` en `~/.cls/toolchains`.
    ClsManaged,
    Path,
    StandardDir,
    KnownPrefix,
    Manual,
}

impl DetectionSource {
    fn priority(self) -> u8 {
        match self {
            Self::Env => 6,
            Self::ClsManaged => 5,
            Self::Path => 4,
            Self::StandardDir => 3,
            Self::KnownPrefix => 2,
            Self::Manual => 1,
        }
    }
}

impl std::fmt::Display for DetectionSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let value = match self {
            Self::Env => "environment variable",
            Self::ClsManaged => "CLS-managed toolchain",
            Self::Path => "PATH",
            Self::StandardDir => "standard directory",
            Self::KnownPrefix => "known package-manager prefix",
            Self::Manual => "manual probe",
        };
        f.write_str(value)
    }
}

/// A detected LLVM prefix.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlvmInstallation {
    /// Root of the installation (`.../LLVM`, `/usr/lib/llvm-18`, ...).
    pub prefix: PathBuf,
    /// Directory containing `clang`, `llvm-config`, `lld-link`, ...
    pub bin_dir: PathBuf,
    /// `llvm-config` (or `llvm-config-<major>`) when present.
    pub llvm_config: Option<PathBuf>,
    pub clang: Option<PathBuf>,
    pub lld_link: Option<PathBuf>,
    /// Version reported by `llvm-config`/`clang`, or inferred from the path.
    pub version: Option<String>,
    /// `llvm-config --host-target` or the `Target:` line of `clang --version`.
    pub host_target: Option<String>,
    /// `llvm-config --targets-built`.
    pub targets_built: Vec<String>,
    /// Any LLVM header was found (`llvm/IR/Module.h` or `llvm-c/Core.h`).
    pub has_headers: bool,
    /// LLVM link library was found (static `.a`/`.lib` or shared `.so`/`.dylib`).
    ///
    /// The historical field name is kept for API compatibility; on Unix a
    /// usable `libLLVM-*.so` also sets this flag.
    pub has_static_libs: bool,
    pub has_llvm_c_dll: bool,
    pub has_llvm_c_lib: bool,
    pub source: DetectionSource,
    /// Include directory used for the header checks, when it exists.
    pub include_dir: Option<PathBuf>,
    /// Library directory used for the library checks, when it exists.
    pub lib_dir: Option<PathBuf>,
    /// `include/llvm/IR/Module.h` exists (full C++ SDK headers).
    pub has_llvm_ir_headers: bool,
    /// `include/llvm-c/Core.h` exists (LLVM-C headers).
    pub has_llvm_c_headers: bool,
    /// Prefix reported by `llvm-config --prefix`, when it differs from `prefix`.
    pub reported_prefix: Option<PathBuf>,
}

/// Result of [`probe`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlvmProbe {
    /// Best installation found, if any.
    pub found: Option<LlvmInstallation>,
    /// Every prefix that was considered (existing or not), deduplicated.
    pub candidates: Vec<PathBuf>,
    /// Concrete problems with what was found.
    pub issues: Vec<String>,
    /// Actionable next steps.
    pub suggestions: Vec<String>,
}

/// Probes the environment, `PATH` and standard install locations.
pub fn probe() -> LlvmProbe {
    let mut issues = Vec::new();
    let mut raw_candidates = Vec::new();

    // 1. Environment variables. llvm-sys looks for LLVM_SYS_<major><minor>_PREFIX
    //    (231, 230, ..., 180). Check the newest first.
    for (name, path) in env_prefix_candidates() {
        add_candidate(&mut raw_candidates, path, DetectionSource::Env, Some(name));
    }

    // 2. PATH: llvm-config is the strongest signal because it can report the
    //    real prefix even when /usr/bin contains only a symlink.
    let path_dirs = platform::path_dirs();
    for name in llvm_config_tool_names() {
        let Some(config) = find_tool_in(&path_dirs, &name) else {
            continue;
        };
        let prefix = query_config_prefix(&config)
            .or_else(|| prefix_from_tool_path(&config))
            .unwrap_or_else(|| config.clone());
        add_candidate(
            &mut raw_candidates,
            prefix,
            DetectionSource::Path,
            Some(format!("PATH: {}", config.display())),
        );
    }
    for name in clang_tool_names() {
        if let Some(clang) = find_tool_in(&path_dirs, &name) {
            if let Some(prefix) = prefix_from_tool_path(&clang) {
                add_candidate(
                    &mut raw_candidates,
                    prefix,
                    DetectionSource::Path,
                    Some(format!("PATH: {}", clang.display())),
                );
            }
        }
    }
    for name in lld_tool_names() {
        if let Some(lld) = find_tool_in(&path_dirs, &name) {
            if let Some(prefix) = prefix_from_tool_path(&lld) {
                add_candidate(
                    &mut raw_candidates,
                    prefix,
                    DetectionSource::Path,
                    Some(format!("PATH: {}", lld.display())),
                );
            }
        }
    }

    // 2b. Instalaciones gestionadas por `clx setup llvm`:
    //     ~/.cls/toolchains/llvm-<version>/
    //     Se buscan antes que los prefijos estándar para que el SDK completo
    //     gane sobre un toolchain parcial como C:\Program Files\LLVM.
    for prefix in managed_toolchain_prefixes() {
        add_candidate(
            &mut raw_candidates,
            prefix,
            DetectionSource::ClsManaged,
            Some("clx setup llvm".to_owned()),
        );
    }

    // 3. Standard platform locations and package-manager prefixes.
    for prefix in platform::standard_prefixes() {
        if prefix.is_dir() {
            add_candidate(
                &mut raw_candidates,
                prefix,
                DetectionSource::StandardDir,
                None,
            );
        }
    }
    for bin in platform::standard_bin_dirs() {
        if bin.is_dir() {
            add_candidate(&mut raw_candidates, bin, DetectionSource::StandardDir, None);
        }
    }
    for prefix in platform::known_prefixes() {
        if prefix.is_dir() {
            add_candidate(
                &mut raw_candidates,
                prefix,
                DetectionSource::KnownPrefix,
                None,
            );
        }
    }

    // 4. macOS Command Line Tools / Xcode: xcrun knows the active developer dir.
    #[cfg(target_os = "macos")]
    if let Some(clang) = platform::xcrun_find("clang") {
        if let Some(prefix) = prefix_from_tool_path(&clang) {
            add_candidate(
                &mut raw_candidates,
                prefix,
                DetectionSource::Path,
                Some("xcrun --find clang".to_owned()),
            );
        }
    }

    let candidates = dedupe_candidates(raw_candidates);
    let candidate_paths: Vec<PathBuf> = candidates.iter().map(|c| c.path.clone()).collect();

    // 5. Probe each existing candidate once.
    let mut installations = Vec::new();
    for candidate in &candidates {
        if !candidate.path.is_dir() {
            if candidate.source == DetectionSource::Env {
                issues.push(format!(
                    "{} points to {}, which does not exist",
                    candidate
                        .origin
                        .as_deref()
                        .unwrap_or("environment variable"),
                    candidate.path.display()
                ));
            }
            continue;
        }
        match probe_prefix_with_source(&candidate.path, candidate.source) {
            Some(installation) => installations.push(installation),
            None => {
                if matches!(
                    candidate.source,
                    DetectionSource::Env | DetectionSource::Path
                ) {
                    issues.push(format!(
                        "{} does not look like an LLVM installation (no llvm-config, clang, lld-link, headers or LLVM libraries)",
                        candidate.describe()
                    ));
                }
            }
        }
    }

    // 6. Deduplicate installations by prefix, preferring the higher-ranked one.
    let mut unique: Vec<LlvmInstallation> = Vec::new();
    for installation in installations {
        if let Some(index) = unique.iter().position(|existing| {
            platform::path_key(&existing.prefix) == platform::path_key(&installation.prefix)
        }) {
            if installation_rank(&installation) > installation_rank(&unique[index]) {
                unique[index] = installation;
            }
        } else {
            unique.push(installation);
        }
    }
    unique.sort_by(|a, b| {
        installation_rank(b)
            .cmp(&installation_rank(a))
            .then_with(|| platform::path_key(&a.prefix).cmp(&platform::path_key(&b.prefix)))
    });

    let found = unique.first().cloned();
    let mut suggestions = Vec::new();

    if let Some(installation) = &found {
        if !sdk_ready(installation) {
            let missing = missing_components(installation);
            issues.push(format!(
                "LLVM at {} is usable as a toolchain but not as a development SDK; missing: {}",
                installation.prefix.display(),
                missing.join(", ")
            ));
            suggestions.extend(install_suggestions());
        } else if !inkwell_ready(installation) {
            issues.push(format!(
                "LLVM at {} has llvm-config and libraries but is missing include/llvm/IR/Module.h; \
                 inkwell/llvm-sys need the full C++ headers, not only LLVM-C",
                installation.prefix.display()
            ));
        }

        if !toolchain_ready(installation) {
            issues.push(format!(
                "LLVM at {} has no clang or lld-link; it cannot compile/link native objects yet",
                installation.prefix.display()
            ));
        }

        if sdk_ready(installation) && installation.source != DetectionSource::Env {
            if let Some(env) = installation
                .version
                .as_deref()
                .and_then(llvm_sys_env_var)
                .or_else(|| llvm_sys_env_var(RECOMMENDED_LLVM_VERSION))
            {
                suggestions.push(format!(
                    "This SDK is ready for llvm-sys/inkwell. Pin it with {}",
                    env_assignment(&env, &installation.prefix)
                ));
            }
        }
    } else {
        issues.push(
            "No LLVM installation was found in LLVM_* environment variables, PATH, or standard install locations"
                .to_owned(),
        );
        suggestions.extend(install_suggestions());
    }

    LlvmProbe {
        found,
        candidates: candidate_paths,
        issues,
        suggestions,
    }
}

/// Probes one prefix. Returns `None` if it does not contain any LLVM tool,
/// configuration, header or library.
pub fn probe_prefix(prefix: &Path) -> Option<LlvmInstallation> {
    probe_prefix_with_source(prefix, DetectionSource::Manual)
}

fn probe_prefix_with_source(prefix: &Path, source: DetectionSource) -> Option<LlvmInstallation> {
    if !prefix.exists() {
        return None;
    }
    let root = normalize_prefix_path(prefix);
    if !root.is_dir() {
        return None;
    }

    let default_bin = if root.join("bin").is_dir() {
        root.join("bin")
    } else {
        root.clone()
    };

    // A provisional lookup lets us query llvm-config --bindir/--includedir/
    // --libdir and find an SDK whose tools live outside <prefix>/bin.
    let provisional_config = find_tool_in(std::slice::from_ref(&default_bin), "llvm-config");
    let config = provisional_config
        .as_deref()
        .map(query_llvm_config)
        .unwrap_or_default();

    let bin_dir = config
        .bindir
        .as_deref()
        .filter(|p| p.is_dir())
        .map(Path::to_path_buf)
        .unwrap_or(default_bin);
    let llvm_config =
        find_tool_in(std::slice::from_ref(&bin_dir), "llvm-config").or(provisional_config);
    let clang = find_tool_in(std::slice::from_ref(&bin_dir), "clang");
    let lld_link = find_tool_in(std::slice::from_ref(&bin_dir), "lld-link");

    let clang_info = clang.as_deref().and_then(inspect_clang);
    let version = config
        .version
        .clone()
        .or_else(|| clang_info.as_ref().and_then(|info| info.version.clone()))
        .or_else(|| version_from_prefix(&root));
    let host_target = config
        .host_target
        .clone()
        .or_else(|| clang_info.and_then(|info| info.target));

    let mut include_candidates = Vec::new();
    if let Some(dir) = &config.includedir {
        include_candidates.push(dir.clone());
    }
    if let Some(reported) = &config.reported_prefix {
        include_candidates.push(reported.join("include"));
    }
    include_candidates.push(root.join("include"));
    let include_dir = include_candidates.into_iter().find(|p| p.is_dir());

    let mut lib_candidates = Vec::new();
    if let Some(dir) = &config.libdir {
        lib_candidates.push(dir.clone());
    }
    if let Some(reported) = &config.reported_prefix {
        lib_candidates.push(reported.join("lib"));
    }
    lib_candidates.push(root.join("lib"));
    let lib_dir = lib_candidates.into_iter().find(|p| p.is_dir());

    let (has_llvm_ir_headers, has_llvm_c_headers) = include_dir
        .as_deref()
        .map(inspect_headers)
        .unwrap_or((false, false));
    let has_headers = has_llvm_ir_headers || has_llvm_c_headers;

    let libs = lib_dir
        .as_deref()
        .map(|dir| inspect_libraries(&bin_dir, dir))
        .unwrap_or_default();

    let usable = llvm_config.is_some()
        || clang.is_some()
        || lld_link.is_some()
        || has_headers
        || libs.linkable
        || libs.llvm_c_dll
        || libs.llvm_c_lib;
    if !usable {
        return None;
    }

    Some(LlvmInstallation {
        prefix: root,
        bin_dir,
        llvm_config,
        clang,
        lld_link,
        version,
        host_target,
        targets_built: config.targets_built,
        has_headers,
        has_static_libs: libs.linkable,
        has_llvm_c_dll: libs.llvm_c_dll,
        has_llvm_c_lib: libs.llvm_c_lib,
        source,
        include_dir,
        lib_dir,
        has_llvm_ir_headers,
        has_llvm_c_headers,
        reported_prefix: config.reported_prefix,
    })
}

/// Finds an executable by name, searching `PATH` and the standard LLVM bin
/// directories. Versioned names (`clang-23`, `llvm-config-18`, ...) are tried
/// as fallbacks.
pub fn find_tool(name: &str) -> Option<PathBuf> {
    let mut dirs = platform::path_dirs();
    dirs.extend(platform::standard_bin_dirs());
    dirs.extend(
        platform::known_prefixes()
            .into_iter()
            .map(|prefix| prefix.join("bin")),
    );
    let dirs = platform::dedupe_paths(dirs);
    if let Some(found) = find_tool_in(&dirs, name) {
        return Some(found);
    }

    #[cfg(target_os = "macos")]
    if name.eq_ignore_ascii_case("clang") {
        return platform::xcrun_find("clang");
    }
    None
}

/// `true` if `llvm-config`, LLVM headers and linkable LLVM libraries are all
/// present. This is what `llvm-sys`/`inkwell` need at build time.
pub fn sdk_ready(inst: &LlvmInstallation) -> bool {
    inst.llvm_config.is_some() && inst.has_headers && inst.has_static_libs
}

/// Stricter than [`sdk_ready`]: requires the full C++ headers that inkwell
/// includes (`llvm/IR/Module.h`). An installation with only LLVM-C headers is
/// enough for C bindings but not for inkwell.
pub fn inkwell_ready(inst: &LlvmInstallation) -> bool {
    sdk_ready(inst) && inst.has_llvm_ir_headers
}

/// `true` if clang or lld-link is present; the prefix can compile/link native
/// objects even if it lacks the development SDK.
pub fn toolchain_ready(inst: &LlvmInstallation) -> bool {
    inst.clang.is_some() || inst.lld_link.is_some()
}

/// Human-readable list of components missing for a full llvm-sys/inkwell SDK.
pub fn missing_components(inst: &LlvmInstallation) -> Vec<String> {
    let mut missing = Vec::new();
    if inst.llvm_config.is_none() {
        missing.push("llvm-config".to_owned());
    }
    if !inst.has_llvm_ir_headers {
        missing.push("include/llvm/IR/Module.h (full LLVM development headers)".to_owned());
    }
    if !inst.has_llvm_c_headers {
        missing.push("include/llvm-c/Core.h (LLVM-C headers)".to_owned());
    }
    if !inst.has_static_libs {
        missing.push(
            "LLVM link libraries (libLLVM*.a/.so/.dylib or LLVM*.lib besides LLVM-C.lib)"
                .to_owned(),
        );
    }
    if !toolchain_ready(inst) {
        missing.push("clang or lld-link (native toolchain)".to_owned());
    }
    missing
}

/// Computes the llvm-sys environment variable for a version, e.g. `23.1.6`
/// becomes `LLVM_SYS_231_PREFIX`.
pub fn llvm_sys_env_var(version: &str) -> Option<String> {
    let mut parts = version.trim().split('.');
    let major = parts.next()?.parse::<u32>().ok()?;
    let minor = parts.next().unwrap_or("0").parse::<u32>().unwrap_or(0);
    if major == 0 {
        return None;
    }
    Some(format!("LLVM_SYS_{major}{minor:01}_PREFIX"))
}

/// Parses the version from `clang --version` (including Apple clang output).
pub fn parse_clang_version(output: &str) -> Option<String> {
    for line in output.lines() {
        let lower = line.to_ascii_lowercase();
        let Some(position) = lower.find("clang version ") else {
            continue;
        };
        let rest = &line[position + "clang version ".len()..];
        if let Some(version) = clean_version_token(rest) {
            return Some(version);
        }
    }
    None
}

/// Parses `llvm-config --version` output.
pub fn parse_llvm_config_version(output: &str) -> Option<String> {
    output
        .lines()
        .find_map(|line| line.split_whitespace().find_map(clean_version_token_exact))
}

/// Normalizes versions such as `llvmorg-23.1.6`, `v23.1.6` or ` 23.1.6 `.
pub fn normalize_version(input: &str) -> Option<String> {
    let mut value = input.trim();
    let lower = value.to_ascii_lowercase();
    if lower.starts_with("llvmorg-") {
        value = &value["llvmorg-".len()..];
    } else if let Some(stripped) = value.strip_prefix('v').or_else(|| value.strip_prefix('V')) {
        value = stripped;
    }
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    let parts: Vec<&str> = value.split('.').collect();
    if parts.len() > 3 {
        return None;
    }
    for part in &parts {
        if part.is_empty() || !part.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
    }
    Some(parts.join("."))
}

fn clean_version_token(raw: &str) -> Option<String> {
    raw.split_whitespace().find_map(clean_version_token_exact)
}

fn clean_version_token_exact(raw: &str) -> Option<String> {
    let token = raw.trim();
    let token = token.trim_matches(|c: char| !(c.is_ascii_digit() || c == '.'));
    let token = token.trim_end_matches('.');
    if token.is_empty() {
        return None;
    }
    let parts: Vec<&str> = token.split('.').collect();
    if parts.len() > 3
        || parts
            .iter()
            .any(|part| !part.chars().all(|c| c.is_ascii_digit()))
    {
        return None;
    }
    Some(parts.join("."))
}

fn version_from_prefix(prefix: &Path) -> Option<String> {
    let name = prefix.file_name()?.to_string_lossy();
    let lower = name.to_ascii_lowercase();
    let start = lower.find("llvm-")? + "llvm-".len();
    let rest = &name[start..];
    let end = rest
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(rest.len());
    let candidate = rest[..end].trim_end_matches('.');
    normalize_version(candidate)
}

fn version_key(version: &str) -> (u32, u32, u32) {
    let mut parts = version.split('.');
    let major = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
    let minor = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
    let patch = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
    (major, minor, patch)
}

fn installation_rank(inst: &LlvmInstallation) -> InstallationRank {
    let consistent_prefix = inst
        .reported_prefix
        .as_ref()
        .map(|p| platform::path_key(p) == platform::path_key(&inst.prefix))
        .unwrap_or(true);
    InstallationRank {
        sdk: u8::from(sdk_ready(inst)),
        headers: u8::from(inst.has_headers),
        static_libs: u8::from(inst.has_static_libs),
        llvm_config: u8::from(inst.llvm_config.is_some()),
        toolchain: u8::from(toolchain_ready(inst)),
        consistent_prefix: u8::from(consistent_prefix),
        version: inst
            .version
            .as_deref()
            .map(version_key)
            .unwrap_or((0, 0, 0)),
        source: inst.source.priority(),
    }
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct InstallationRank {
    sdk: u8,
    headers: u8,
    static_libs: u8,
    llvm_config: u8,
    toolchain: u8,
    consistent_prefix: u8,
    version: (u32, u32, u32),
    source: u8,
}

#[derive(Debug, Clone, Default)]
struct LlvmConfigInfo {
    version: Option<String>,
    reported_prefix: Option<PathBuf>,
    includedir: Option<PathBuf>,
    libdir: Option<PathBuf>,
    bindir: Option<PathBuf>,
    host_target: Option<String>,
    targets_built: Vec<String>,
}

fn query_llvm_config(path: &Path) -> LlvmConfigInfo {
    let mut info = LlvmConfigInfo::default();
    if !platform::is_runnable(path) {
        return info;
    }
    info.version = query_config(path, "--version").and_then(|s| parse_llvm_config_version(&s));
    info.reported_prefix = query_config(path, "--prefix")
        .map(PathBuf::from)
        .filter(|p| p.is_dir());
    info.includedir = query_config(path, "--includedir").map(PathBuf::from);
    info.libdir = query_config(path, "--libdir").map(PathBuf::from);
    info.bindir = query_config(path, "--bindir").map(PathBuf::from);
    info.host_target = query_config(path, "--host-target").filter(|s| !s.is_empty());
    info.targets_built = query_config(path, "--targets-built")
        .map(|s| split_targets(&s))
        .unwrap_or_default();
    info
}

fn query_config(path: &Path, arg: &str) -> Option<String> {
    let output = platform::run_command(path, &[arg], CONFIG_TIMEOUT)?;
    if !output.success {
        return None;
    }
    let value = output.stdout_trimmed();
    (!value.is_empty()).then(|| value.to_owned())
}

fn split_targets(value: &str) -> Vec<String> {
    value
        .split(|c: char| c.is_whitespace() || c == ',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(str::to_owned)
        .collect()
}

#[derive(Debug, Clone)]
struct ClangInfo {
    version: Option<String>,
    target: Option<String>,
}

fn inspect_clang(path: &Path) -> Option<ClangInfo> {
    if !platform::is_runnable(path) {
        return None;
    }
    let output = platform::run_command(path, &["--version"], TOOL_VERSION_TIMEOUT)?;
    if !output.success && output.stdout.trim().is_empty() {
        return None;
    }
    let version = parse_clang_version(&output.stdout);
    let target = output
        .stdout
        .lines()
        .find_map(|line| line.trim().strip_prefix("Target:"))
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    Some(ClangInfo { version, target })
}

#[derive(Debug, Default)]
struct LibraryInfo {
    linkable: bool,
    llvm_c_dll: bool,
    llvm_c_lib: bool,
}

fn inspect_libraries(bin_dir: &Path, lib_dir: &Path) -> LibraryInfo {
    let mut info = LibraryInfo::default();
    for directory in [bin_dir, lib_dir] {
        let Ok(entries) = fs::read_dir(directory) else {
            continue;
        };
        for entry in entries.flatten() {
            if !entry.path().is_file() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if name == "llvm-c.dll" {
                info.llvm_c_dll = true;
            }
            if name == "llvm-c.lib"
                || name == "llvm-c.a"
                || name.contains("libllvm-c.so")
                || name.starts_with("libllvm-c") && name.ends_with(".dylib")
            {
                info.llvm_c_lib = true;
            }
            if is_llvm_link_library(&name) {
                info.linkable = true;
            }
        }
    }
    info
}

fn is_llvm_link_library(name: &str) -> bool {
    // LLVM-C.lib in the official Windows package is an import library for
    // LLVM-C.dll, not the static archives llvm-sys wants. Other LLVM*.lib
    // files are real static libraries.
    if name == "llvm-c.lib" {
        return false;
    }
    if name.ends_with(".lib") && name.starts_with("llvm") {
        return true;
    }
    name.starts_with("libllvm")
        && (name.ends_with(".a") || name.ends_with(".dylib") || name.contains(".so"))
}

fn inspect_headers(include_dir: &Path) -> (bool, bool) {
    (
        include_dir
            .join("llvm")
            .join("IR")
            .join("Module.h")
            .is_file(),
        include_dir.join("llvm-c").join("Core.h").is_file(),
    )
}

fn normalize_prefix_path(path: &Path) -> PathBuf {
    let mut normalized = path.to_path_buf();

    // LLVM_DIR is often set to LLVMConfig.cmake or to lib/cmake/llvm.
    if normalized.is_file() {
        if let Some(parent) = normalized.parent() {
            normalized = parent.to_path_buf();
        }
    }
    let is_cmake_package_dir = normalized
        .file_name()
        .map(|name| {
            let name = name.to_string_lossy();
            name == "llvm" || name.starts_with("llvm-")
        })
        .unwrap_or(false)
        && normalized
            .parent()
            .and_then(Path::file_name)
            .is_some_and(|name| name.eq_ignore_ascii_case("cmake"))
        && normalized
            .parent()
            .and_then(Path::parent)
            .and_then(Path::file_name)
            .is_some_and(|name| name.eq_ignore_ascii_case("lib"));
    if is_cmake_package_dir {
        if let Some(root) = normalized
            .parent()
            .and_then(Path::parent)
            .and_then(Path::parent)
        {
            normalized = root.to_path_buf();
        }
    }

    if normalized
        .file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case("bin"))
    {
        if let Some(parent) = normalized.parent() {
            if !parent.as_os_str().is_empty() {
                normalized = parent.to_path_buf();
            }
        }
    }
    normalized
}

fn prefix_from_tool_path(tool: &Path) -> Option<PathBuf> {
    let bin_dir = tool.parent()?;
    if bin_dir
        .file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case("bin"))
    {
        Some(bin_dir.parent()?.to_path_buf())
    } else {
        Some(bin_dir.to_path_buf())
    }
}

fn query_config_prefix(config: &Path) -> Option<PathBuf> {
    if !platform::is_runnable(config) {
        return None;
    }
    query_config(config, "--prefix")
        .map(PathBuf::from)
        .filter(|path| path.is_dir())
}

fn find_tool_in(dirs: &[PathBuf], name: &str) -> Option<PathBuf> {
    let variants = tool_variants(name);
    find_tool_with_variants(dirs, &variants)
}

fn find_tool_with_variants(dirs: &[PathBuf], variants: &[String]) -> Option<PathBuf> {
    for variant in variants {
        for dir in dirs {
            let candidate = dir.join(variant);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn tool_variants(name: &str) -> Vec<String> {
    let stem = if name.to_ascii_lowercase().ends_with(".exe") {
        &name[..name.len() - 4]
    } else {
        name
    };
    let mut bases = vec![stem.to_owned()];
    if !stem
        .chars()
        .last()
        .is_some_and(|character| character.is_ascii_digit())
    {
        for major in (MIN_LLVM_MAJOR..=MAX_LLVM_MAJOR).rev() {
            bases.push(format!("{stem}-{major}"));
        }
    }
    bases
        .into_iter()
        .map(|base| platform::tool_filename(&base))
        .collect()
}

fn llvm_config_tool_names() -> Vec<String> {
    tool_variants("llvm-config")
}

fn clang_tool_names() -> Vec<String> {
    tool_variants("clang")
}

fn lld_tool_names() -> Vec<String> {
    tool_variants("lld-link")
}

/// Directorios `llvm-*` bajo `~/.cls/toolchains`, ordenados por versión
/// descendente. No falla si el directorio no existe.
fn managed_toolchain_prefixes() -> Vec<PathBuf> {
    let root = platform::default_install_root();
    let Ok(entries) = fs::read_dir(&root) else {
        return Vec::new();
    };
    let mut prefixes: Vec<PathBuf> = entries
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.to_ascii_lowercase().starts_with("llvm-"))
                .unwrap_or(false)
        })
        .collect();
    prefixes.sort_by(|a, b| {
        let va = version_from_prefix(a);
        let vb = version_from_prefix(b);
        vb.as_deref()
            .map(version_key)
            .cmp(&va.as_deref().map(version_key))
    });
    prefixes
}

fn env_prefix_candidates() -> Vec<(String, PathBuf)> {
    let mut candidates = Vec::new();
    // llvm-sys encodes <major><minor> without a dot: 23.1 -> LLVM_SYS_231_PREFIX.
    for version in (180..=240).rev() {
        let name = format!("LLVM_SYS_{version}_PREFIX");
        if let Some(path) = platform::env_path(&name) {
            candidates.push((name, path));
        }
    }
    for name in ["LLVM_HOME", "LLVM_PREFIX", "LLVM_DIR", "LLVM_ROOT"] {
        if let Some(path) = platform::env_path(name) {
            candidates.push((name.to_owned(), path));
        }
    }
    candidates
}

#[derive(Debug, Clone)]
struct Candidate {
    path: PathBuf,
    source: DetectionSource,
    origin: Option<String>,
}

impl Candidate {
    fn describe(&self) -> String {
        match &self.origin {
            Some(origin) => format!("{origin} (prefix {})", self.path.display()),
            None => format!("{} ({})", self.path.display(), self.source),
        }
    }
}

fn add_candidate(
    candidates: &mut Vec<Candidate>,
    path: PathBuf,
    source: DetectionSource,
    origin: Option<String>,
) {
    let path = normalize_prefix_path(&path);
    let key = platform::path_key(&path);
    if let Some(existing) = candidates
        .iter_mut()
        .find(|candidate| platform::path_key(&candidate.path) == key)
    {
        if source.priority() > existing.source.priority() {
            existing.source = source;
            existing.origin = origin;
        }
        return;
    }
    candidates.push(Candidate {
        path,
        source,
        origin,
    });
}

fn dedupe_candidates(mut candidates: Vec<Candidate>) -> Vec<Candidate> {
    candidates.sort_by(|a, b| {
        b.source
            .priority()
            .cmp(&a.source.priority())
            .then_with(|| platform::path_key(&a.path).cmp(&platform::path_key(&b.path)))
    });
    candidates
}

fn env_assignment(variable: &str, prefix: &Path) -> String {
    if cfg!(windows) {
        format!("set {variable}={}", prefix.display())
    } else {
        format!("export {variable}={}", prefix.display())
    }
}

fn install_suggestions() -> Vec<String> {
    let version = RECOMMENDED_LLVM_VERSION;
    let env = llvm_sys_env_var(version).unwrap_or_else(|| "LLVM_SYS_231_PREFIX".to_owned());
    let mut suggestions = vec![
        format!(
            "Run `clx setup llvm --version {version}` to download a full LLVM SDK into ~/.cls/toolchains/llvm-{version}/"
        ),
        format!(
            "Set {env} to the SDK prefix after installing, for example {}",
            env_assignment(&env, Path::new("<llvm-sdk-prefix>"))
        ),
    ];
    let os = platform::OsFamily::current();
    let major = version.split('.').next().unwrap_or("23");
    match os {
        platform::OsFamily::Windows => suggestions.push(format!(
            "On Windows download `clang+llvm-{version}-x86_64-pc-windows-msvc.tar.xz` from GitHub releases; \
             the official `LLVM-*-win64.exe` installer ships clang/lld but not llvm-config, headers or static libs"
        )),
        platform::OsFamily::Linux => suggestions.push(format!(
            "On Debian/Ubuntu install the SDK packages, e.g. `sudo apt install llvm-{major}-dev clang-{major} lld-{major}`"
        )),
        platform::OsFamily::MacOs => suggestions.push(format!(
            "On macOS use Homebrew: `brew install llvm@{major}` and set {env}=$(brew --prefix llvm@{major})"
        )),
        platform::OsFamily::Other => suggestions.push(
            "Install a full LLVM SDK from your package manager or build LLVM from source".to_owned(),
        ),
    }
    suggestions
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{write_file, TempDir};

    #[test]
    fn parses_clang_versions() {
        assert_eq!(
            parse_clang_version(
                "clang version 23.1.4 (https://github.com/llvm)\nTarget: x86_64-pc-windows-msvc"
            ),
            Some("23.1.4".to_owned())
        );
        assert_eq!(
            parse_clang_version(
                "Apple clang version 16.0.0 (clang-1600.0.26.6)\nTarget: arm64-apple-darwin"
            ),
            Some("16.0.0".to_owned())
        );
        assert_eq!(parse_clang_version("something else"), None);
    }

    #[test]
    fn parses_llvm_config_versions() {
        assert_eq!(
            parse_llvm_config_version("23.1.6\n"),
            Some("23.1.6".to_owned())
        );
        assert_eq!(
            parse_llvm_config_version("LLVM version 18.1.8\n"),
            Some("18.1.8".to_owned())
        );
        assert_eq!(parse_llvm_config_version("not a version"), None);
    }

    #[test]
    fn normalizes_versions() {
        assert_eq!(
            normalize_version("llvmorg-23.1.6"),
            Some("23.1.6".to_owned())
        );
        assert_eq!(normalize_version(" v18.1.8 "), Some("18.1.8".to_owned()));
        assert_eq!(normalize_version("23"), Some("23".to_owned()));
        assert_eq!(normalize_version("23.x"), None);
        assert_eq!(normalize_version("23.1.6-beta"), None);
    }

    #[test]
    fn derives_llvm_sys_environment_variable() {
        assert_eq!(
            llvm_sys_env_var("23.1.6").as_deref(),
            Some("LLVM_SYS_231_PREFIX")
        );
        assert_eq!(
            llvm_sys_env_var("18.1.8").as_deref(),
            Some("LLVM_SYS_181_PREFIX")
        );
        assert_eq!(
            llvm_sys_env_var("18.0.0").as_deref(),
            Some("LLVM_SYS_180_PREFIX")
        );
    }

    #[test]
    fn derives_version_from_prefix_name() {
        assert_eq!(
            version_from_prefix(Path::new("/usr/lib/llvm-18")),
            Some("18".to_owned())
        );
        assert_eq!(
            version_from_prefix(Path::new("/opt/llvm-23.1.6")),
            Some("23.1.6".to_owned())
        );
        assert_eq!(
            version_from_prefix(Path::new(r"C:\Program Files\LLVM")),
            None
        );
    }

    #[test]
    fn normalizes_bin_and_cmake_prefixes() {
        assert_eq!(
            normalize_prefix_path(Path::new("/usr/lib/llvm-18/bin")),
            PathBuf::from("/usr/lib/llvm-18")
        );
        assert_eq!(
            normalize_prefix_path(Path::new("/opt/llvm/lib/cmake/llvm")),
            PathBuf::from("/opt/llvm")
        );
        let temp = TempDir::new("cmake-prefix");
        let root = temp.path().join("llvm");
        let config = root
            .join("lib")
            .join("cmake")
            .join("llvm")
            .join("LLVMConfig.cmake");
        write_file(&config, "");
        assert_eq!(normalize_prefix_path(&config), root);
    }

    #[test]
    fn toolchain_only_prefix_is_not_sdk_ready() {
        let temp = TempDir::new("toolchain-only");
        let root = temp.path().join("llvm-23.1.4");
        write_file(&root.join("bin").join(platform::tool_filename("clang")), "");
        write_file(
            &root.join("bin").join(platform::tool_filename("lld-link")),
            "",
        );
        write_file(&root.join("bin").join("LLVM-C.dll"), "");
        if cfg!(windows) {
            write_file(&root.join("lib").join("LLVM-C.lib"), "");
        }

        let installation = probe_prefix(&root).expect("toolchain detected");
        assert!(toolchain_ready(&installation));
        assert!(!sdk_ready(&installation));
        assert!(!installation.has_headers);
        assert!(installation.llvm_config.is_none());
        assert_eq!(installation.version.as_deref(), Some("23.1.4"));
        assert!(installation.has_llvm_c_dll);
        if cfg!(windows) {
            assert!(installation.has_llvm_c_lib);
            assert!(!installation.has_static_libs);
        }
        let missing = missing_components(&installation);
        assert!(missing.iter().any(|item| item == "llvm-config"));
    }

    #[test]
    fn fake_sdk_prefix_is_ready() {
        let temp = TempDir::new("fake-sdk");
        let root = temp.path().join("llvm-23.1.6");
        write_file(&root.join("bin").join(platform::tool_filename("clang")), "");
        write_file(
            &root.join("bin").join(platform::tool_filename("lld-link")),
            "",
        );
        write_file(
            &root
                .join("bin")
                .join(platform::tool_filename("llvm-config")),
            "",
        );
        write_file(
            &root
                .join("include")
                .join("llvm")
                .join("IR")
                .join("Module.h"),
            "",
        );
        write_file(&root.join("include").join("llvm-c").join("Core.h"), "");
        if cfg!(windows) {
            write_file(&root.join("lib").join("LLVMCore.lib"), "");
            write_file(&root.join("lib").join("LLVM-C.lib"), "");
            write_file(&root.join("bin").join("LLVM-C.dll"), "");
        } else {
            write_file(&root.join("lib").join("libLLVM-23.a"), "");
        }

        let installation = probe_prefix(&root).expect("SDK detected");
        assert!(installation.has_headers);
        assert!(installation.has_llvm_ir_headers);
        assert!(installation.has_llvm_c_headers);
        assert!(installation.has_static_libs);
        assert!(installation.llvm_config.is_some());
        assert!(sdk_ready(&installation));
        assert!(inkwell_ready(&installation));
        assert!(toolchain_ready(&installation));
        assert!(missing_components(&installation).is_empty());
        assert_eq!(installation.version.as_deref(), Some("23.1.6"));

        let via_bin = probe_prefix(&root.join("bin")).expect("SDK detected through bin/");
        assert_eq!(via_bin.prefix, root);
        assert!(sdk_ready(&via_bin));
    }

    #[test]
    fn c_headers_alone_are_not_inkwell_ready() {
        let temp = TempDir::new("c-only");
        let root = temp.path().join("llvm-18.1.8");
        write_file(
            &root
                .join("bin")
                .join(platform::tool_filename("llvm-config")),
            "",
        );
        write_file(&root.join("include").join("llvm-c").join("Core.h"), "");
        if cfg!(windows) {
            write_file(&root.join("lib").join("LLVMCore.lib"), "");
        } else {
            write_file(&root.join("lib").join("libLLVM-18.so"), "");
        }

        let installation = probe_prefix(&root).expect("C SDK detected");
        assert!(sdk_ready(&installation));
        assert!(!inkwell_ready(&installation));
        assert!(missing_components(&installation)
            .iter()
            .any(|item| item.contains("llvm/IR/Module.h")));
    }

    #[test]
    fn missing_prefix_returns_none() {
        let temp = TempDir::new("missing");
        assert!(probe_prefix(&temp.path().join("does-not-exist")).is_none());
    }

    #[test]
    fn find_tool_returns_none_for_unknown_binary() {
        assert!(find_tool("cls-toolchain-definitely-not-installed").is_none());
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "depends on the machine's installed LLVM; run with --ignored manually"]
    fn windows_real_llvm_probe() {
        let root = Path::new(r"C:\Program Files\LLVM");
        if !root.exists() {
            eprintln!("skipped: {root:?} does not exist");
            return;
        }
        let installation =
            probe_prefix(root).expect("the official LLVM install should be detected");
        eprintln!("{installation:#?}");
        assert!(installation.clang.is_some());
        assert!(installation.lld_link.is_some());
        assert!(installation.has_llvm_c_dll);
        assert!(installation.has_llvm_c_lib);
        assert!(installation.llvm_config.is_none());
        assert!(!installation.has_llvm_ir_headers);
        assert!(!installation.has_llvm_c_headers);
        assert!(!sdk_ready(&installation));
        assert!(toolchain_ready(&installation));
        assert!(installation
            .version
            .as_deref()
            .is_some_and(|version| version.starts_with("23.")));
    }
}
