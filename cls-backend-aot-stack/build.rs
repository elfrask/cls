//! Enlaza el backend AOT contra la API C de LLVM.
//!
//! El SDK oficial de LLVM 23.1.6 para Windows incluye `LLVM-C.dll` y su import
//! lib `LLVM-C.lib`, pero las librerías estáticas usan `rpmalloc` y chocan con
//! el CRT de Rust. Para evitar ese problema enlazamos dinámicamente contra
//! `LLVM-C` (o `LLVM` en Unix) y dejamos que `llvm-sys` no linkee por su cuenta
//! (`no-llvm-linking`).
//!
//! El build portable no ejecuta nada de esto: sólo se activa con la feature
//! `inkwell`.

use std::env;
use std::path::{Path, PathBuf};

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=LLVM_SYS_231_PREFIX");
    println!("cargo:rerun-if-env-changed=LLVM_HOME");
    println!("cargo:rerun-if-env-changed=LLVM_PREFIX");

    if env::var_os("CARGO_FEATURE_INKWELL").is_none() {
        return;
    }

    let prefix = find_llvm_prefix().unwrap_or_else(|| {
        panic!(
            "no se encontró un SDK LLVM para el backend AOT.\n\
             Ejecutá `clx setup llvm` o seteá LLVM_SYS_231_PREFIX al prefijo del SDK."
        )
    });

    let lib_dir = prefix.join("lib");
    if !lib_dir.is_dir() {
        panic!(
            "el prefijo LLVM '{}' no tiene directorio lib/",
            prefix.display()
        );
    }

    let (link_name, found) = choose_library(&lib_dir).unwrap_or_else(|| {
        panic!(
            "no se encontró LLVM-C/libLLVM en '{}'.\n\
             En Windows se espera LLVM-C.lib; en Unix libLLVM-C.so o libLLVM*.so.",
            lib_dir.display()
        )
    });

    // Wrappers de LLVMInitializeAll* (static inline en llvm-c/Target.h).
    // llvm-sys los omite con `disable-alltargets-init`; los compilamos acá.
    let include_dir = prefix.join("include");
    cc::Build::new()
        .include(&include_dir)
        .file("src/llvm_target_wrappers.c")
        .warnings(false)
        .compile("cls_llvm_target_wrappers");

    println!("cargo:rustc-link-search=native={}", lib_dir.display());
    println!("cargo:rustc-link-lib=dylib={}", link_name);
    println!(
        "cargo:warning=AOT/inkwell: usando {} desde {}",
        found.display(),
        prefix.display()
    );

    // Windows resuelve las DLL antes de main(); el loader no consulta
    // LLVM_SYS_*PREFIX. Copiamos LLVM-C.dll junto a los binarios de test/dev
    // para que `cargo test --features inkwell` funcione sin tocar el PATH.
    #[cfg(target_os = "windows")]
    copy_runtime_dll(&prefix);
}

#[cfg(target_os = "windows")]
fn copy_runtime_dll(prefix: &Path) {
    let dll = prefix.join("bin").join("LLVM-C.dll");
    if !dll.is_file() {
        println!(
            "cargo:warning=AOT/inkwell: no se encontró {}; agregá el bin del SDK al PATH",
            dll.display()
        );
        return;
    }
    println!("cargo:rerun-if-changed={}", dll.display());

    let Some(out_dir) = env::var_os("OUT_DIR").map(PathBuf::from) else {
        return;
    };
    // OUT_DIR = target/<profile>/build/<pkg>-<hash>/out
    let Some(profile_dir) = out_dir.ancestors().nth(3) else {
        return;
    };
    for dir in [profile_dir.to_path_buf(), profile_dir.join("deps")] {
        if !dir.is_dir() {
            continue;
        }
        let dest = dir.join("LLVM-C.dll");
        // Se copia siempre: si el SDK se actualiza, la DLL vieja no debe quedar.
        if let Err(e) = std::fs::copy(&dll, &dest) {
            println!(
                "cargo:warning=AOT/inkwell: no se pudo copiar LLVM-C.dll a {}: {}",
                dest.display(),
                e
            );
        }
    }
}

fn choose_library(lib_dir: &Path) -> Option<(&'static str, PathBuf)> {
    #[cfg(target_os = "windows")]
    {
        let path = lib_dir.join("LLVM-C.lib");
        if path.is_file() {
            return Some(("LLVM-C", path));
        }
        None
    }

    #[cfg(not(target_os = "windows"))]
    {
        for name in ["libLLVM-C.so", "libLLVM-C.dylib"] {
            let path = lib_dir.join(name);
            if path.is_file() {
                return Some(("LLVM-C", path));
            }
        }
        // En distribuciones normales la API C vive dentro de libLLVM.
        if let Ok(entries) = std::fs::read_dir(lib_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
                if name.starts_with("libLLVM")
                    && (name.ends_with(".so") || name.contains(".so.") || name.ends_with(".dylib"))
                {
                    return Some(("LLVM", path));
                }
            }
        }
        None
    }
}

fn find_llvm_prefix() -> Option<PathBuf> {
    for key in ["LLVM_SYS_231_PREFIX", "LLVM_HOME", "LLVM_PREFIX"] {
        if let Ok(value) = env::var(key) {
            let path = PathBuf::from(value);
            if path.is_dir() {
                return Some(path);
            }
        }
    }

    let mut candidates: Vec<PathBuf> = Vec::new();
    // Primero los SDKs gestionados por `clx setup llvm`, que sí traen
    // headers y una librería enlazable. En Windows `C:\Program Files\LLVM`
    // suele ser sólo el toolchain oficial (clang/lld) y no alcanza para inkwell.
    push_cls_toolchains(&mut candidates);
    if cfg!(target_os = "windows") {
        if let Ok(program_files) = env::var("ProgramFiles") {
            candidates.push(Path::new(&program_files).join("LLVM"));
        }
        if let Ok(program_files_x86) = env::var("ProgramFiles(x86)") {
            candidates.push(Path::new(&program_files_x86).join("LLVM"));
        }
    } else {
        candidates.push(PathBuf::from("/usr/lib/llvm-23"));
        candidates.push(PathBuf::from("/usr/local/opt/llvm"));
        candidates.push(PathBuf::from("/opt/homebrew/opt/llvm"));
        candidates.push(PathBuf::from("/opt/llvm"));
    }

    // Preferir un prefijo que realmente tenga headers y una lib enlazable.
    if let Some(sdk) = candidates.iter().find(|p| has_sdk(p)) {
        return Some(sdk.clone());
    }
    candidates.into_iter().find(|p| p.is_dir())
}

fn push_cls_toolchains(candidates: &mut Vec<PathBuf>) {
    let home = if cfg!(target_os = "windows") {
        env::var("USERPROFILE").ok()
    } else {
        env::var("HOME").ok()
    };
    let Some(home) = home else { return };
    let toolchains = Path::new(&home).join(".cls").join("toolchains");
    candidates.push(toolchains.join("llvm-23.1.6"));
    if let Ok(entries) = std::fs::read_dir(&toolchains) {
        let mut managed: Vec<PathBuf> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                path.is_dir()
                    && path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .map(|name| name.to_ascii_lowercase().starts_with("llvm-"))
                        .unwrap_or(false)
            })
            .collect();
        managed.sort();
        managed.reverse();
        candidates.extend(managed);
    }
}

fn has_sdk(prefix: &Path) -> bool {
    let headers = prefix.join("include").join("llvm-c").join("Target.h");
    if !headers.is_file() {
        return false;
    }
    #[cfg(target_os = "windows")]
    {
        prefix.join("lib").join("LLVM-C.lib").is_file()
    }
    #[cfg(not(target_os = "windows"))]
    {
        choose_library(&prefix.join("lib")).is_some()
    }
}
