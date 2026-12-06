//! `clx run/build --backend aot`: pipeline AOT nativo (F3).
//!
//! Reutiliza el frontend/typeck y el flatten de imports del motor JIT
//! (`cls-jit`), y delega en `cls-backend-aot-stack`:
//!
//! ```text
//! .clsx -> lexer/parser -> typeck -> flatten -> CIR -> LLVM -> objeto
//!       -> link con cls-aot-runtime -> ejecutable
//! ```
//!
//! Sin el feature `aot` de `clx` el backend devuelve un error accionable
//! (el build portable de `clx` no enlaza LLVM). Con `--features aot` el
//! feature propaga `inkwell` a `cls-backend-aot-stack`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Instant;

use cls_backend_aot_stack::AotStackCompile;
use cls_backend_api::{
    ArtifactPayload, BackendCompile, BackendOptions, BackendRequest, CodegenTarget, OutputKind,
};
use cls_core::config::types::TypesConfig;
use cls_core::config::ModuleManifest;
use cls_core::error::Span;
use cls_core::frontend::ast::{Module as ClsModule, Target};
use cls_core::frontend::builtins::inject_builtins;
use cls_core::frontend::{Lexer, Parser};
use cls_core::middleware::types::Type;
use cls_core::middleware::TypeChecker;

/// Programa listo para el backend AOT.
struct Prepared {
    module: ClsModule,
    types: HashMap<Span, Type>,
    target: Target,
    source_hash: u64,
    module_name: String,
}

/// Ejecuta un programa con el backend AOT.
pub fn run(
    entry: &str,
    app_args: &[String],
    target_str: Option<&str>,
    extra_paths: Vec<PathBuf>,
) -> i32 {
    let timing = std::env::var_os("CLS_AOT_TIMING").is_some();
    let started = Instant::now();
    let prepared = match prepare(entry, target_str, extra_paths) {
        Ok(prepared) => prepared,
        Err(message) => {
            eprintln!("{message}");
            return 1;
        }
    };
    if timing {
        eprintln!("[AOT-TIMING] frontend: {:?}", started.elapsed());
    }

    let compile_started = Instant::now();
    let executable = match compile_executable(&prepared, entry) {
        Ok(bytes) => bytes,
        Err(message) => {
            eprintln!("{message}");
            return 1;
        }
    };
    if timing {
        eprintln!(
            "[AOT-TIMING] compilar+enlazar: {:?} ({} bytes)",
            compile_started.elapsed(),
            executable.len()
        );
    }

    let path = temp_executable_path();
    if let Some(parent) = path.parent() {
        if let Err(error) = std::fs::create_dir_all(parent) {
            eprintln!("no se pudo crear '{}': {error}", parent.display());
            return 1;
        }
    }
    if let Err(error) = std::fs::write(&path, &executable) {
        eprintln!("no se pudo escribir '{}': {error}", path.display());
        return 1;
    }
    make_executable(&path);

    let run_started = Instant::now();
    let status = std::process::Command::new(&path).args(app_args).status();
    if timing {
        eprintln!("[AOT-TIMING] ejecución: {:?}", run_started.elapsed());
    }

    if std::env::var_os("CLS_AOT_KEEP_TEMP").is_none() {
        let _ = std::fs::remove_dir_all(path.parent().unwrap_or(Path::new(".")));
    } else {
        eprintln!("[AOT] ejecutable: {}", path.display());
    }

    match status {
        Ok(status) => status.code().unwrap_or(1),
        Err(error) => {
            eprintln!("no se pudo ejecutar '{}': {error}", path.display());
            1
        }
    }
}

/// Compila un programa a ejecutable nativo y lo escribe en `output`.
pub fn build(
    entry: &str,
    output: &str,
    target_str: Option<&str>,
    extra_paths: Vec<PathBuf>,
) -> i32 {
    let timing = std::env::var_os("CLS_AOT_TIMING").is_some();
    let started = Instant::now();
    let prepared = match prepare(entry, target_str, extra_paths) {
        Ok(prepared) => prepared,
        Err(message) => {
            eprintln!("{message}");
            return 1;
        }
    };
    if timing {
        eprintln!("[AOT-TIMING] frontend: {:?}", started.elapsed());
    }

    let compile_started = Instant::now();
    let executable = match compile_executable(&prepared, entry) {
        Ok(bytes) => bytes,
        Err(message) => {
            eprintln!("{message}");
            return 1;
        }
    };
    if timing {
        eprintln!(
            "[AOT-TIMING] compilar+enlazar: {:?} ({} bytes)",
            compile_started.elapsed(),
            executable.len()
        );
    }

    let output = native_output_path(output);
    if let Some(parent) = output.parent() {
        if parent != Path::new("") {
            if let Err(error) = std::fs::create_dir_all(parent) {
                eprintln!("no se pudo crear '{}': {error}", parent.display());
                return 1;
            }
        }
    }
    if let Err(error) = std::fs::write(&output, &executable) {
        eprintln!("no se pudo escribir '{}': {error}", output.display());
        return 1;
    }
    make_executable(&output);
    eprintln!(
        "ejecutable AOT: {} ({} bytes)",
        output.display(),
        executable.len()
    );
    0
}

fn prepare(
    entry: &str,
    target_str: Option<&str>,
    extra_paths: Vec<PathBuf>,
) -> Result<Prepared, String> {
    let source = std::fs::read_to_string(entry)
        .map_err(|error| format!("Error al leer '{entry}': {error}"))?;
    let tokens = Lexer::new(&source)
        .tokenize()
        .map_err(|error| format!("Error de sintaxis en '{entry}': {error}"))?;
    let mut module = Parser::new(tokens)
        .parse()
        .map_err(|error| format!("Error de parseo en '{entry}': {error}"))?;
    inject_builtins(&mut module);

    let base_dir = Path::new(entry)
        .parent()
        .unwrap_or(Path::new("."))
        .to_path_buf();
    let manifest = ModuleManifest::find_in_dir(&base_dir);

    if !extra_paths.is_empty() {
        cls_jit::resolve::set_extra_module_paths(extra_paths);
    }

    let mut seen = HashSet::new();
    let mut imports: Vec<(String, String, ClsModule)> = Vec::new();
    cls_jit::resolve::load_import_modules(
        &module,
        &base_dir,
        &mut seen,
        &mut imports,
        manifest.as_ref(),
    )
    .map_err(|error| format!("Error resolviendo imports: {error}"))?;

    // Mismo desplazamiento de spans que el motor JIT: cada módulo importado
    // ocupa una franja de 100k líneas para que los carets no colisionen.
    for (index, (_path, _source, imported)) in imports.iter_mut().enumerate() {
        let offset = 100_000u32 * (index as u32 + 1);
        cls_core::frontend::span_shift::shift_module(imported, offset);
    }

    let prelude: Vec<(String, ClsModule)> = imports
        .iter()
        .map(|(path, _source, imported)| (path.clone(), imported.clone()))
        .collect();

    let config = TypesConfig {
        check: true,
        strict: true,
        no_implicit_any: true,
        null_safety: true,
    };
    let mut checker = TypeChecker::new(config);
    checker.register_host_intrinsics(&[]);
    checker
        .check_with_prelude(&module, &prelude)
        .map_err(|error| format!("Error de tipos en '{entry}': {error}"))?;
    if let Some(diagnostic) = checker.diagnostics().iter().find(|diagnostic| {
        matches!(
            diagnostic.severity,
            cls_core::error::diagnostic::Severity::Error
        )
    }) {
        return Err(format!(
            "Error de tipos en '{entry}': {}",
            diagnostic.message
        ));
    }

    let target = match target_str {
        Some(value) => Target::parse(value),
        None => Target::host(),
    };
    let flattened = cls_jit::flatten::flatten_imports(&module, &prelude);
    let module_name = Path::new(entry)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("app")
        .to_owned();

    Ok(Prepared {
        module: flattened,
        types: checker.type_map().clone(),
        target,
        source_hash: fnv1a(source.as_bytes()),
        module_name,
    })
}

fn compile_executable(prepared: &Prepared, entry: &str) -> Result<Vec<u8>, String> {
    let codegen = CodegenTarget::native(host_triple());
    let mut options = BackendOptions::aot();
    options.common.module_name = prepared.module_name.clone();
    options.common.require_main = true;
    options.common.output = OutputKind::Executable;

    let request = BackendRequest {
        ast: &prepared.module,
        types: &prepared.types,
        target: &prepared.target,
        codegen: &codegen,
        options: &options,
        host_intrinsics: &[],
        source_hash: prepared.source_hash,
        module_name: &prepared.module_name,
        base_dir: Path::new(entry).parent().unwrap_or(Path::new(".")),
    };

    let backend = AotStackCompile::for_host();
    let artifact = backend.compile(&request).map_err(|error| {
        let mut message = format!("Error AOT: {}", error.message);
        if let Some(span) = error.span {
            message.push_str(&format!(" ({}:{})", span.start_line, span.start_col));
        }
        for note in &error.notes {
            message.push_str(&format!("\n  nota: {note}"));
        }
        message
    })?;

    match artifact.payload {
        ArtifactPayload::Native(native) => native
            .executable
            .ok_or_else(|| "el backend AOT no devolvió un ejecutable".to_owned()),
        ArtifactPayload::Wasm(_) => Err("el backend AOT devolvió WASM".to_owned()),
    }
}

fn host_triple() -> &'static str {
    if cfg!(target_os = "windows") {
        "x86_64-pc-windows-msvc"
    } else if cfg!(target_os = "macos") {
        if cfg!(target_arch = "aarch64") {
            "aarch64-apple-darwin"
        } else {
            "x86_64-apple-darwin"
        }
    } else if cfg!(target_arch = "aarch64") {
        "aarch64-unknown-linux-gnu"
    } else {
        "x86_64-unknown-linux-gnu"
    }
}

fn native_output_path(output: &str) -> PathBuf {
    let path = PathBuf::from(output);
    if cfg!(windows) && path.extension().is_none() {
        path.with_extension("exe")
    } else {
        path
    }
}

fn temp_executable_path() -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("cls-aot-run-{}-{nanos}", std::process::id()));
    dir.join(if cfg!(windows) { "app.exe" } else { "app" })
}

#[cfg(unix)]
fn make_executable(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    if let Ok(metadata) = std::fs::metadata(path) {
        let mut permissions = metadata.permissions();
        permissions.set_mode(permissions.mode() | 0o755);
        let _ = std::fs::set_permissions(path, permissions);
    }
}

#[cfg(not(unix))]
fn make_executable(_path: &Path) {}

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in bytes {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}
