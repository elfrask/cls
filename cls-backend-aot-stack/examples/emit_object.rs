//! Emite un objeto/IR/bitcode/asm/ejecutable AOT desde un archivo `.clsx`.
//!
//! Requiere `--features inkwell`. Uso:
//!
//! ```text
//! cargo run -p cls-backend-aot-stack --features inkwell \
//!   --example emit_object -- programa.clsx --emit exe -o programa
//! ```
//!
//! `--emit` acepta `obj` (default), `ll`, `bc`, `asm` y `exe` (F3). Si no se
//! pasa `-o`, escribe `<stem>.<ext>` junto al fuente (o imprime a stdout para
//! `ll`). Para `exe` hace falta `cargo build -p cls-aot-runtime`.

use std::path::{Path, PathBuf};

use cls_backend_aot_stack::AotStackCompile;
use cls_backend_api::{
    ArtifactPayload, BackendCompile, BackendOptions, BackendRequest, CodegenTarget, OutputKind,
};
use cls_core::config::types::TypesConfig;
use cls_core::frontend::ast::Target;
use cls_core::frontend::builtins::inject_builtins;
use cls_core::frontend::{Lexer, Parser};
use cls_core::middleware::TypeChecker;

fn main() {
    if let Err(message) = run() {
        eprintln!("error: {message}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let mut input: Option<PathBuf> = None;
    let mut output: Option<PathBuf> = None;
    let mut emit = "obj".to_owned();

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-o" | "--output" => {
                output = Some(PathBuf::from(args.next().ok_or("`-o` requiere un path")?));
            }
            "--emit" => {
                emit = args.next().ok_or("`--emit` requiere obj|ll|bc|asm|exe")?;
            }
            "-h" | "--help" => {
                print_help();
                return Ok(());
            }
            other if other.starts_with('-') => {
                return Err(format!("opción desconocida '{other}'"));
            }
            other => {
                if input.is_some() {
                    return Err("sólo se acepta un archivo de entrada".to_owned());
                }
                input = Some(PathBuf::from(other));
            }
        }
    }

    let input = input.ok_or("falta el archivo .clsx (usá --help)")?;
    let source = std::fs::read_to_string(&input)
        .map_err(|error| format!("no se pudo leer '{}': {error}", input.display()))?;
    let base_dir = input.parent().unwrap_or(Path::new("."));
    let stem = input
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("module");

    let tokens = Lexer::new(&source)
        .tokenize()
        .map_err(|error| format!("lexer: {error}"))?;
    let mut module = Parser::new(tokens)
        .parse()
        .map_err(|error| format!("parser: {error}"))?;
    inject_builtins(&mut module);

    let config = TypesConfig {
        check: true,
        strict: true,
        no_implicit_any: true,
        null_safety: true,
    };
    let mut checker = TypeChecker::new(config);
    checker.register_host_intrinsics(&[]);
    checker
        .check(&module)
        .map_err(|error| format!("typeck: {error}"))?;

    let target = Target::host();
    let codegen = CodegenTarget::native(host_triple());
    let mut options = BackendOptions::aot();
    options.common.require_main = true;
    options.common.module_name = stem.to_owned();
    options.common.emit_ir = emit == "ll";
    options.common.output = match emit.as_str() {
        "obj" => OutputKind::Object,
        "ll" => OutputKind::LlvmIr,
        "bc" => OutputKind::Bitcode,
        "asm" => OutputKind::Assembly,
        "exe" => OutputKind::Executable,
        other => return Err(format!("--emit desconocido '{other}' (obj|ll|bc|asm|exe)")),
    };

    let request = BackendRequest {
        ast: &module,
        types: checker.type_map(),
        target: &target,
        codegen: &codegen,
        options: &options,
        host_intrinsics: &[],
        source_hash: fnv1a(source.as_bytes()),
        module_name: stem,
        base_dir,
    };

    let backend = AotStackCompile::for_host();
    let artifact = backend.compile(&request).map_err(|error| {
        let mut message = error.message.clone();
        if let Some(span) = error.span {
            message.push_str(&format!(
                " ({}:{}:{})",
                input.display(),
                span.start_line,
                span.start_col
            ));
        }
        for note in &error.notes {
            message.push_str(&format!("\n  nota: {note}"));
        }
        message
    })?;

    let ArtifactPayload::Native(native) = &artifact.payload else {
        return Err("el backend devolvió un artefacto WASM".to_owned());
    };

    match emit.as_str() {
        "ll" => {
            let ir = native.ir.as_deref().unwrap_or("");
            if let Some(path) = output {
                std::fs::write(&path, ir).map_err(|error| {
                    format!("no se pudo escribir '{}': {error}", path.display())
                })?;
                eprintln!("IR: {}", path.display());
            } else {
                print!("{ir}");
            }
        }
        "bc" => {
            let path = output.unwrap_or_else(|| default_output(&input, "bc"));
            std::fs::write(&path, native.bitcode.as_deref().unwrap_or(&[]))
                .map_err(|error| format!("no se pudo escribir '{}': {error}", path.display()))?;
            eprintln!("bitcode: {}", path.display());
        }
        "asm" => {
            let path = output.unwrap_or_else(|| default_output(&input, "s"));
            std::fs::write(&path, native.assembly.as_deref().unwrap_or(""))
                .map_err(|error| format!("no se pudo escribir '{}': {error}", path.display()))?;
            eprintln!("asm: {}", path.display());
        }
        "exe" => {
            let path = output.unwrap_or_else(|| default_output(&input, exe_ext()));
            let bytes = native
                .executable
                .as_deref()
                .ok_or("el backend no devolvió un ejecutable")?;
            std::fs::write(&path, bytes)
                .map_err(|error| format!("no se pudo escribir '{}': {error}", path.display()))?;
            eprintln!("ejecutable: {} ({} bytes)", path.display(), bytes.len());
        }
        _ => {
            let path = output.unwrap_or_else(|| default_output(&input, object_ext()));
            std::fs::write(&path, &native.object)
                .map_err(|error| format!("no se pudo escribir '{}': {error}", path.display()))?;
            eprintln!(
                "objeto: {} ({} bytes, {:?}, needs: {})",
                path.display(),
                native.object.len(),
                native.object_format,
                artifact.metadata.needs.join(", ")
            );
        }
    }

    Ok(())
}

fn default_output(input: &Path, extension: &str) -> PathBuf {
    input.with_extension(extension)
}

fn object_ext() -> &'static str {
    if cfg!(target_os = "windows") {
        "obj"
    } else {
        "o"
    }
}

fn exe_ext() -> &'static str {
    if cfg!(target_os = "windows") {
        "exe"
    } else {
        "bin"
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

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in bytes {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn print_help() {
    println!(
        "Uso: emit_object <archivo.clsx> [--emit obj|ll|bc|asm|exe] [-o salida]\n\
         \n\
         Compila el subset escalar de CLS a un objeto/ejecutable nativo con\n\
         LLVM/inkwell. Requiere `--features inkwell`, un SDK LLVM detectado por\n\
         build.rs y, para `exe`, `cargo build -p cls-aot-runtime`."
    );
}
