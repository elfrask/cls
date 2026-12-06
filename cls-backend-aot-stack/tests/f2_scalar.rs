//! F2: 30+ programas escalares que deben emitir un objeto nativo válido,
//! determinista y con el triple correcto. **No se ejecutan** (eso es F3).
//!
//! Requiere `--features inkwell` y un SDK LLVM detectado por `build.rs`.
//! En Windows el binario de test necesita `LLVM-C.dll` junto al ejecutable;
//! `build.rs` la copia a `target/debug[/deps]`.

#![cfg(feature = "inkwell")]

mod support;

use support::programs::PROGRAMS;

use std::path::{Path, PathBuf};
use std::process::Command;

use cls_backend_aot_stack::AotStackCompile;
use cls_backend_api::{
    ArtifactPayload, BackendCompile, BackendOptions, BackendRequest, CodegenTarget,
    CompileArtifact, ObjectFormat, OutputKind, SymbolKind,
};
use cls_core::config::types::TypesConfig;
use cls_core::frontend::ast::{Module, Target};
use cls_core::frontend::builtins::inject_builtins;
use cls_core::frontend::{Lexer, Parser};
use cls_core::middleware::TypeChecker;

fn typecheck(
    source: &str,
) -> (
    Module,
    std::collections::HashMap<cls_core::error::Span, cls_core::middleware::types::Type>,
) {
    let tokens = Lexer::new(source).tokenize().expect("lexer");
    let mut module = Parser::new(tokens).parse().expect("parser");
    inject_builtins(&mut module);
    let config = TypesConfig {
        check: true,
        strict: true,
        no_implicit_any: true,
        null_safety: true,
    };
    let mut checker = TypeChecker::new(config);
    checker.register_host_intrinsics(&[]);
    checker.check(&module).expect("typeck");
    (module, checker.type_map().clone())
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

fn compile(source: &str, output: OutputKind, emit_ir: bool) -> CompileArtifact {
    let (module, types) = typecheck(source);
    let target = Target::host();
    let codegen = CodegenTarget::native(host_triple());
    let mut options = BackendOptions::aot();
    options.common.output = output;
    options.common.emit_ir = emit_ir;
    options.common.require_main = true;
    options.common.module_name = "f2-scalar".to_owned();

    let request = BackendRequest {
        ast: &module,
        types: &types,
        target: &target,
        codegen: &codegen,
        options: &options,
        host_intrinsics: &[],
        source_hash: 0x1234_5678_9abc_def0,
        module_name: "f2-scalar",
        base_dir: Path::new("."),
    };

    let backend = AotStackCompile::for_host();
    backend.compile(&request).expect("codegen F2")
}

fn native_artifact(artifact: &CompileArtifact) -> &cls_backend_api::NativeArtifact {
    match &artifact.payload {
        ArtifactPayload::Native(native) => native,
        ArtifactPayload::Wasm(_) => panic!("aot-stack devolvió WASM"),
    }
}

fn object_magic_ok(bytes: &[u8], format: ObjectFormat) -> bool {
    match format {
        ObjectFormat::Coff => bytes.starts_with(&[0x64, 0x86]),
        ObjectFormat::Elf => bytes.starts_with(b"\x7fELF"),
        ObjectFormat::MachO => {
            bytes.starts_with(&[0xcf, 0xfa, 0xed, 0xfe])
                || bytes.starts_with(&[0xce, 0xfa, 0xed, 0xfe])
        }
    }
}

#[test]
fn thirty_scalar_programs_emit_valid_deterministic_objects() {
    let expected_format = if cfg!(target_os = "windows") {
        ObjectFormat::Coff
    } else if cfg!(target_os = "macos") {
        ObjectFormat::MachO
    } else {
        ObjectFormat::Elf
    };

    assert!(
        PROGRAMS.len() >= 30,
        "la suite F2 debe tener al menos 30 programas (tiene {})",
        PROGRAMS.len()
    );

    for program in PROGRAMS {
        let name = program.name;
        let source = program.source;
        let artifact = compile(source, OutputKind::Object, true);
        let native = native_artifact(&artifact);

        assert_eq!(
            artifact.metadata.codegen,
            CodegenTarget::native(host_triple()),
            "{name}: codegen distinto"
        );
        assert_eq!(native.object_format, expected_format, "{name}: formato");
        assert!(
            object_magic_ok(&native.object, expected_format),
            "{name}: magic inválido ({} bytes)",
            native.object.len()
        );
        assert!(!native.object.is_empty(), "{name}: objeto vacío");
        assert!(!native.has_debug_info, "{name}: F2 no emite debug info");
        assert!(
            artifact
                .metadata
                .needs
                .iter()
                .all(|symbol| !symbol.is_empty()),
            "{name}: needs inválido"
        );

        let main = native
            .symbols
            .iter()
            .find(|symbol| symbol.export_name == "main")
            .unwrap_or_else(|| panic!("{name}: falta el símbolo main"));
        assert_eq!(main.kind, SymbolKind::Entry, "{name}: main no es Entry");
        assert_eq!(main.params, vec![cls_backend_api::AbiType::I64], "{name}");
        assert_eq!(
            main.ret,
            Some(cls_backend_api::AbiType::I64),
            "{name}: main no devuelve i64"
        );

        let ir = native
            .ir
            .as_ref()
            .unwrap_or_else(|| panic!("{name}: sin IR"));
        assert!(
            ir.contains(&format!("target triple = \"{}\"", host_triple())),
            "{name}: triple ausente en IR"
        );
        assert!(
            ir.contains("define i64 @main(i64"),
            "{name}: main no tiene firma AOT esperada"
        );

        // Determinismo: dos compilaciones del mismo fuente deben producir los
        // mismos bytes (sin timestamps ni rutas temporales).
        let again = compile(source, OutputKind::Object, false);
        let again = native_artifact(&again);
        assert_eq!(
            native.object, again.object,
            "{name}: el objeto no es determinista"
        );
    }
}

#[test]
fn print_programs_declare_runtime_needs() {
    let artifact = compile(
        "function main(args: String[]) -> int { print(42, 1.5, true); return 0; };",
        OutputKind::Object,
        false,
    );
    let native = native_artifact(&artifact);
    for symbol in [
        "cls_rt_print_i64",
        "cls_rt_print_f64",
        "cls_rt_print_bool",
        "cls_rt_print_end",
    ] {
        assert!(
            artifact.metadata.needs.iter().any(|need| need == symbol),
            "falta need {symbol}: {:?}",
            artifact.metadata.needs
        );
    }
    assert!(native
        .symbols
        .iter()
        .any(|symbol| symbol.export_name == "main"));
}

#[test]
fn emits_llvm_ir_and_bitcode() {
    let source = "function main(args: String[]) -> int { return 7; };";

    let artifact = compile(source, OutputKind::LlvmIr, true);
    let native = native_artifact(&artifact);
    let ir = native.ir.as_ref().expect("IR");
    assert!(ir.contains("define i64 @main"));
    assert!(ir.contains("ret i64 7"));

    let artifact = compile(source, OutputKind::Bitcode, false);
    let native = native_artifact(&artifact);
    let bitcode = native.bitcode.as_ref().expect("bitcode");
    assert!(
        bitcode.starts_with(b"BC\xc0\xde"),
        "magic bitcode inválido: {:?}",
        &bitcode[..bitcode.len().min(4)]
    );
    assert!(!native.object.is_empty(), "el bitcode también deja objeto");
}

#[test]
fn emits_native_assembly() {
    let artifact = compile(
        "function main(args: String[]) -> int { return 1 + 2; };",
        OutputKind::Assembly,
        false,
    );
    let native = native_artifact(&artifact);
    let assembly = native.assembly.as_ref().expect("assembly");
    assert!(
        assembly.contains("main") || assembly.contains("_main"),
        "ensamblador sin main:\n{assembly}"
    );
    assert!(!native.object.is_empty());
}

#[test]
fn llvm_readobj_accepts_the_object() {
    let tool = readobj_path();
    let Some(tool) = tool else {
        eprintln!("llvm-readobj no disponible; se omite la validación externa");
        return;
    };

    let artifact = compile(
        "function add(a: int, b: int) -> int { return a + b; }
         function main(args: String[]) -> int { return add(2, 3); };",
        OutputKind::Object,
        false,
    );
    let native = native_artifact(&artifact);

    let path = temp_object_path("readobj");
    std::fs::write(&path, &native.object).expect("write objeto");
    let output = Command::new(&tool)
        .arg("--file-headers")
        .arg(&path)
        .output()
        .expect("llvm-readobj");
    let _ = std::fs::remove_file(&path);

    assert!(
        output.status.success(),
        "llvm-readobj falló: {}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("Format:") || stdout.contains("COFF"),
        "salida inesperada de llvm-readobj:\n{stdout}"
    );
}

fn readobj_path() -> Option<PathBuf> {
    let backend = AotStackCompile::for_host();
    let toolchain = backend.toolchain.as_ref()?;
    let name = if cfg!(windows) {
        "llvm-readobj.exe"
    } else {
        "llvm-readobj"
    };
    let candidate = toolchain.bin_dir.join(name);
    candidate.is_file().then_some(candidate)
}

fn temp_object_path(tag: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    std::env::temp_dir().join(format!("cls-f2-{tag}-{}-{nanos}.o", std::process::id()))
}
