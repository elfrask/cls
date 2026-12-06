//! Link driver del backend AOT (F3).
//!
//! Enlaza el objeto emitido por LLVM con `cls-aot-runtime` para producir un
//! ejecutable nativo. No depende de LLVM: sólo invoca un linker/driver C.
//!
//! Estrategia:
//!
//! - **Windows/MSVC:** `clang.exe` del SDK LLVM (o del `PATH`), que descubre
//!   MSVC/Windows SDK y agrega las librerías por defecto.
//! - **Linux:** `clang`/`cc` + `-no-pie` y las libs que necesita la staticlib
//!   de Rust (`pthread`, `dl`, `m`, `rt`, `util`, `gcc_s`).
//! - **macOS:** `clang` + frameworks mínimos de la staticlib.
//!
//! El runtime se busca en `AotOptions::runtime_lib`, `CLS_AOT_RUNTIME_LIB`,
//! junto al ejecutable y en `target/{debug,release}` (ver [`find_runtime_lib`]).

use std::path::PathBuf;
use std::process::Command;

use cls_backend_api::AotOptions;
use cls_toolchain::LlvmInstallation;

/// Datos para enlazar un ejecutable AOT.
pub struct LinkRequest<'a> {
    pub object: &'a [u8],
    pub triple: &'a str,
    pub output_name: &'a str,
    pub options: &'a AotOptions,
    pub toolchain: Option<&'a LlvmInstallation>,
}

/// Enlaza `object` con el runtime y devuelve los bytes del ejecutable.
pub fn link_executable(request: &LinkRequest<'_>) -> Result<Vec<u8>, String> {
    let linker = find_linker(request.options, request.toolchain).ok_or_else(|| {
        "no se encontró `clang` para enlazar el ejecutable AOT (instalá LLVM con \
         `clx setup llvm --install` o definí `AotOptions::linker`)"
            .to_owned()
    })?;
    let runtime = find_runtime_lib(request.options.runtime_lib.as_deref()).ok_or_else(|| {
        "no se encontró el runtime nativo (`cls_aot_runtime.lib` / \
         `libcls_aot_runtime.a`): compilalo con `cargo build -p cls-aot-runtime` \
         o definí `AotOptions::runtime_lib` / `CLS_AOT_RUNTIME_LIB`"
            .to_owned()
    })?;

    let temp = temp_dir();
    std::fs::create_dir_all(&temp)
        .map_err(|error| format!("no se pudo crear '{}': {error}", temp.display()))?;
    let stem = file_stem(request.output_name);
    let object_path = temp.join(if cfg!(windows) {
        format!("{stem}.obj")
    } else {
        format!("{stem}.o")
    });
    let output_path = temp.join(if cfg!(windows) {
        format!("{stem}.exe")
    } else {
        stem
    });
    std::fs::write(&object_path, request.object)
        .map_err(|error| format!("no se pudo escribir '{}': {error}", object_path.display()))?;

    let mut command = Command::new(&linker);
    command
        .arg("-o")
        .arg(&output_path)
        .arg(&object_path)
        .arg(&runtime);

    for arg in platform_link_args(request.triple) {
        command.arg(arg);
    }
    if let Some(script) = &request.options.linker_script {
        command.arg(format!("-Wl,-T,{script}"));
    }
    if let Some(sysroot) = &request.options.sysroot {
        command.arg(format!("--sysroot={sysroot}"));
    }

    let output = command.output().map_err(|error| {
        format!(
            "no se pudo ejecutar el linker '{}': {error}",
            linker.display()
        )
    })?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let mut detail = String::new();
        if !stdout.trim().is_empty() {
            detail.push_str(stdout.trim_end());
            detail.push('\n');
        }
        if !stderr.trim().is_empty() {
            detail.push_str(stderr.trim_end());
            detail.push('\n');
        }
        // Se conserva el directorio para diagnóstico; el path se reporta.
        return Err(format!(
            "el linker '{}' falló ({}):\n{}artefactos: {}",
            linker.display(),
            output.status,
            detail,
            temp.display()
        ));
    }

    let bytes = std::fs::read(&output_path).map_err(|error| {
        format!(
            "el linker terminó pero no se pudo leer '{}': {error}",
            output_path.display()
        )
    })?;
    if bytes.is_empty() {
        return Err(format!(
            "el linker produjo un ejecutable vacío ('{}')",
            output_path.display()
        ));
    }

    if std::env::var_os("CLS_AOT_KEEP_TEMP").is_none() {
        let _ = std::fs::remove_dir_all(&temp);
    } else {
        eprintln!("[AOT] artefactos de link en {}", temp.display());
    }

    Ok(bytes)
}

/// Nombre de archivo seguro para los artefactos temporales del link.
fn file_stem(name: &str) -> String {
    let stem: String = name
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .collect();
    if stem.is_empty() {
        "program".to_owned()
    } else {
        stem
    }
}

fn platform_link_args(triple: &str) -> Vec<String> {
    let lower = triple.to_ascii_lowercase();
    if lower.contains("windows") || lower.contains("msvc") {
        // La staticlib de Rust con std referencia estos DLL import libs; clang
        // agrega kernel32/ucrt por su cuenta, pero no todos los de std.
        [
            "ws2_32",
            "synchronization",
            "ntdll",
            "userenv",
            "advapi32",
            "bcrypt",
            "dbghelp",
        ]
        .iter()
        .map(|name| format!("-l{name}"))
        .collect()
    } else if lower.contains("apple") || lower.contains("darwin") || lower.contains("macos") {
        vec![
            "-lpthread".to_owned(),
            "-lm".to_owned(),
            "-framework".to_owned(),
            "Security".to_owned(),
            "-framework".to_owned(),
            "Foundation".to_owned(),
        ]
    } else {
        vec![
            "-no-pie".to_owned(),
            "-lpthread".to_owned(),
            "-ldl".to_owned(),
            "-lm".to_owned(),
            "-lrt".to_owned(),
            "-lutil".to_owned(),
            "-lgcc_s".to_owned(),
        ]
    }
}

fn temp_dir() -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    std::env::temp_dir().join(format!("cls-aot-link-{}-{nanos}", std::process::id()))
}

/// Busca el runtime nativo del AOT.
pub fn find_runtime_lib(explicit: Option<&str>) -> Option<PathBuf> {
    if let Some(path) = explicit {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Some(path);
        }
    }
    if let Some(path) = std::env::var_os("CLS_AOT_RUNTIME_LIB") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Some(path);
        }
    }

    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            dirs.push(dir.to_path_buf());
            if let Some(parent) = dir.parent() {
                dirs.push(parent.to_path_buf());
            }
        }
    }
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    dirs.push(cwd.clone());
    if let Some(target) = target_dir() {
        dirs.push(target.join("debug"));
        dirs.push(target.join("release"));
    }
    dirs.push(cwd.join("target").join("debug"));
    dirs.push(cwd.join("target").join("release"));

    for dir in dirs {
        for name in runtime_lib_names() {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn runtime_lib_names() -> &'static [&'static str] {
    if cfg!(windows) {
        &["cls_aot_runtime.lib", "libcls_aot_runtime.a"]
    } else {
        &["libcls_aot_runtime.a"]
    }
}

fn target_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("CARGO_TARGET_DIR") {
        let path = PathBuf::from(dir);
        return Some(if path.is_absolute() {
            path
        } else {
            std::env::current_dir().ok()?.join(path)
        });
    }
    None
}

/// Busca el linker (clang/cc) según opciones, toolchain y `PATH`.
pub fn find_linker(options: &AotOptions, toolchain: Option<&LlvmInstallation>) -> Option<PathBuf> {
    if let Some(explicit) = &options.linker {
        let path = PathBuf::from(explicit);
        if path.is_file() {
            return Some(path);
        }
        if let Some(found) = find_in_path(explicit) {
            return Some(found);
        }
    }

    let mut names: Vec<&str> = Vec::new();
    if cfg!(windows) {
        names.extend(["clang.exe", "clang"]);
    } else {
        names.extend(["clang", "cc"]);
    }

    if let Some(toolchain) = toolchain {
        for name in &names {
            let candidate = toolchain.bin_dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    for name in names {
        if let Some(found) = find_in_path(name) {
            return Some(found);
        }
    }
    None
}

fn find_in_path(binary: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join(binary);
        if candidate.is_file() {
            return Some(candidate);
        }
        #[cfg(windows)]
        {
            let exe = dir.join(format!("{binary}.exe"));
            if exe.is_file() {
                return Some(exe);
            }
        }
    }
    None
}

/// Ruta del runtime o un error explicativo (para CLI/embeddings).
pub fn require_runtime_lib(explicit: Option<&str>) -> Result<PathBuf, String> {
    find_runtime_lib(explicit).ok_or_else(|| {
        format!(
            "no se encontró el runtime nativo del AOT. Compilalo con \
             `cargo build -p cls-aot-runtime` o definí CLS_AOT_RUNTIME_LIB \
             (busqué '{}')",
            runtime_lib_names().join("', '")
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_missing_runtime_is_reported() {
        let error =
            require_runtime_lib(Some("definitely-not-a-runtime.lib")).expect_err("debe fallar");
        assert!(error.contains("cargo build -p cls-aot-runtime"));
    }

    #[test]
    fn runtime_names_match_the_platform() {
        let names = runtime_lib_names();
        if cfg!(windows) {
            assert!(names.contains(&"cls_aot_runtime.lib"));
        } else {
            assert!(names.contains(&"libcls_aot_runtime.a"));
        }
    }

    #[test]
    fn linker_is_discovered_from_the_host_toolchain() {
        let Some(toolchain) = cls_toolchain::probe().found else {
            return;
        };
        let _ = find_linker(&AotOptions::default(), Some(&toolchain));
    }
}
