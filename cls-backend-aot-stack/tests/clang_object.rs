//! Spike obligatorio de la F1: compilar LLVM IR a un objeto nativo con
//! `clang`, sin inkwell ni `llvm-sys`.
//!
//! El test busca `clang` con [`cls_toolchain::probe`] (y cae a `PATH`), escribe
//! un `.ll` mínimo en un directorio temporal, ejecuta:
//!
//! ```text
//! clang -c spike.ll -o spike.obj --target=<triple-del-host>
//! ```
//!
//! y verifica el magic del archivo resultante (COFF/ELF/Mach-O). Si no hay
//! `clang`, imprime un aviso y termina OK: CI sin LLVM no debe fallar.

#![forbid(unsafe_code)]

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

/// IR mínimo: una función exportable y un `main` que la llama.
const IR: &str = r#"
define i64 @sum(i64 %a, i64 %b) {
entry:
  %r = add i64 %a, %b
  ret i64 %r
}

define i32 @main() {
entry:
  %sum = call i64 @sum(i64 20, i64 22)
  %ret = trunc i64 %sum to i32
  ret i32 %ret
}
"#;

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let path = env::temp_dir().join(format!(
            "cls-aot-stack-{label}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&path).expect("crear directorio temporal");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn find_clang() -> Option<PathBuf> {
    if let Some(installation) = cls_toolchain::probe().found {
        if let Some(clang) = installation.clang {
            return Some(clang);
        }
    }
    cls_toolchain::find_tool("clang")
}

fn host_triple() -> String {
    let arch = env::consts::ARCH;
    if cfg!(windows) {
        match arch {
            "x86_64" => "x86_64-pc-windows-msvc".to_owned(),
            "aarch64" => "aarch64-pc-windows-msvc".to_owned(),
            other => format!("{other}-pc-windows-msvc"),
        }
    } else if cfg!(target_os = "macos") {
        match arch {
            "aarch64" => "arm64-apple-darwin".to_owned(),
            "x86_64" => "x86_64-apple-darwin".to_owned(),
            other => format!("{other}-apple-darwin"),
        }
    } else if cfg!(target_os = "linux") {
        match arch {
            "x86_64" => "x86_64-unknown-linux-gnu".to_owned(),
            "aarch64" => "aarch64-unknown-linux-gnu".to_owned(),
            other => format!("{other}-unknown-linux-gnu"),
        }
    } else {
        format!("{arch}-unknown-{}", env::consts::OS)
    }
}

fn clang_invocations(ir: &Path, object: &Path, triple: &str) -> Vec<Vec<String>> {
    let ir = ir.to_string_lossy().into_owned();
    let object = object.to_string_lossy().into_owned();
    let target = format!("--target={triple}");
    vec![
        // `clang` reconoce .ll por extensión; es la forma más simple.
        vec![
            "-c".to_owned(),
            ir.clone(),
            "-o".to_owned(),
            object.clone(),
            target.clone(),
        ],
        // Fallback explícito por si una versión no infiere el lenguaje.
        vec![
            "-x".to_owned(),
            "ir".to_owned(),
            "-c".to_owned(),
            ir,
            "-o".to_owned(),
            object,
            target,
        ],
    ]
}

fn render_command(program: &Path, args: &[String]) -> String {
    let mut rendered = program.display().to_string();
    for arg in args {
        rendered.push(' ');
        if arg.contains(' ') {
            rendered.push('"');
            rendered.push_str(arg);
            rendered.push('"');
        } else {
            rendered.push_str(arg);
        }
    }
    rendered
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ObjectFormat {
    Coff,
    Elf,
    MachO,
}

impl ObjectFormat {
    fn name(self) -> &'static str {
        match self {
            Self::Coff => "COFF",
            Self::Elf => "ELF",
            Self::MachO => "Mach-O",
        }
    }
}

fn expected_object_format() -> Option<ObjectFormat> {
    if cfg!(windows) {
        Some(ObjectFormat::Coff)
    } else if cfg!(target_os = "macos") {
        Some(ObjectFormat::MachO)
    } else if cfg!(target_os = "linux") {
        Some(ObjectFormat::Elf)
    } else {
        None
    }
}

fn magic_matches(bytes: &[u8], format: ObjectFormat) -> bool {
    match format {
        ObjectFormat::Coff => {
            // IMAGE_FILE_MACHINE_* little-endian: AMD64, I386, ARM64, ARMNT.
            bytes.len() >= 2
                && matches!(
                    (bytes[0], bytes[1]),
                    (0x64, 0x86) | (0x4c, 0x01) | (0xaa, 0x64) | (0xc4, 0x01)
                )
        }
        ObjectFormat::Elf => bytes.starts_with(&[0x7f, b'E', b'L', b'F']),
        ObjectFormat::MachO => {
            bytes.starts_with(&[0xcf, 0xfa, 0xed, 0xfe])
                || bytes.starts_with(&[0xfe, 0xed, 0xfa, 0xcf])
                || bytes.starts_with(&[0xce, 0xfa, 0xed, 0xfe])
                || bytes.starts_with(&[0xfe, 0xed, 0xfa, 0xce])
        }
    }
}

fn hex_magic(bytes: &[u8]) -> String {
    bytes
        .iter()
        .take(4)
        .map(|byte| format!("{byte:02x}"))
        .collect::<Vec<_>>()
        .join(" ")
}

#[test]
fn clang_compiles_minimal_llvm_ir_to_a_native_object() {
    let Some(clang) = find_clang() else {
        eprintln!(
            "[spike] SKIP: no se encontró clang. Instalá LLVM o poné clang en PATH para \
             ejecutar este spike."
        );
        return;
    };

    let temp = TempDir::new("clang-object");
    let source = temp.path().join("spike.ll");
    let object = temp.path().join(if cfg!(windows) {
        "spike.obj"
    } else {
        "spike.o"
    });
    fs::write(&source, IR).expect("escribir spike.ll");

    let triple = host_triple();
    let invocations = clang_invocations(&source, &object, &triple);
    let mut failures = Vec::new();
    let mut command_used = None;

    for args in invocations {
        let rendered = render_command(&clang, &args);
        eprintln!("[spike] ejecutando: {rendered}");
        match Command::new(&clang).args(&args).output() {
            Ok(output) if output.status.success() => {
                command_used = Some(rendered);
                break;
            }
            Ok(output) => failures.push(format!(
                "`{rendered}` terminó con {}\nstdout:\n{}\nstderr:\n{}",
                output.status,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            )),
            Err(error) => failures.push(format!("`{rendered}` no se pudo ejecutar: {error}")),
        }
    }

    let Some(command) = command_used else {
        panic!(
            "clang existe ({}) pero no pudo compilar el IR mínimo:\n{}",
            clang.display(),
            failures.join("\n---\n")
        );
    };

    let metadata = fs::metadata(&object).expect("el objeto compilado debe existir");
    assert!(metadata.is_file(), "{} no es un archivo", object.display());
    assert!(metadata.len() > 0, "el objeto compilado está vacío");

    let bytes = fs::read(&object).expect("leer el objeto compilado");
    if let Some(expected) = expected_object_format() {
        assert!(
            magic_matches(&bytes, expected),
            "magic {} no corresponde a {} (triple {triple})",
            hex_magic(&bytes),
            expected.name()
        );
        println!(
            "[spike] OK: {} bytes, magic {}, formato {}",
            bytes.len(),
            hex_magic(&bytes),
            expected.name()
        );
    } else {
        println!(
            "[spike] OK: {} bytes, magic {} (SO sin verificación de formato)",
            bytes.len(),
            hex_magic(&bytes)
        );
    }
    println!("[spike] comando: {command}");
    println!("[spike] objeto: {} ({triple})", object.display());
}
