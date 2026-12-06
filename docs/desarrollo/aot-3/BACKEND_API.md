# API común de backends

## 1. Objetivo

Formalizar el contrato que hoy existe de facto entre el typeck y el emisor WASM:

```
Module (AST aplanado) + HashMap<Span, Type> + Target + opciones + host surface
```

La API debe permitir:

- compilar a WASM portable (default, wasmtime/wasmi);
- compilar a objeto nativo (LLVM/inkwell);
- validar sin emitir;
- elegir backend en runtime sin `Mutex`;
- mantener el nodo wasm/browser libre de LLVM;
- conservar spans y diagnósticos.

## 2. Ubicación

Crate nuevo: `cls-backend-api`.

```toml
[package]
name = "cls-backend-api"
version.workspace = true
edition.workspace = true
license.workspace = true

[dependencies]
cls-core = { workspace = true }
serde = { version = "1", features = ["derive"] }
```

No depende de `wasm-encoder`, `wasmparser`, `wasmtime`, `wasmi`, `inkwell`, `llvm-sys`, `cls-jit` ni `cls-runtime`.

## 3. Tipos de entrada

```rust
pub const BACKEND_API_VERSION: u32 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BackendId {
    WasmPortable,
    AotStack,
}

/// Alias estable del type map. En fase 2 puede ser un newtype con Deref.
pub type TypeMap = HashMap<Span, Type>;

pub struct BackendRequest<'a> {
    /// AST fusionado por flatten_imports; spans ya desplazados.
    pub ast: &'a Module,
    /// Span desplazado -> Type. Exactamente TypeChecker::type_map().
    pub types: &'a TypeMap,
    /// Módulos originales (entry + imports) con offset de línea.
    pub modules: &'a [ModuleUnit<'a>],
    /// Target CLS para `when`.
    pub target: &'a Target,
    /// Target real de codegen.
    pub codegen: &'a CodegenTarget,
    pub options: &'a BackendOptions,
    /// Intrinsics e imports permitidos.
    pub host: &'a HostSurface<'a>,
    /// Fuentes y offsets para errores y DWARF.
    pub sources: &'a SourceMap<'a>,
    pub unit: &'a CompileUnit<'a>,
}

pub struct ModuleUnit<'a> {
    pub path: String,
    /// 100000 * (i + 1), igual que el JIT actual.
    pub span_offset: u32,
    pub ast: &'a Module,
    pub source: Option<&'a str>,
}

pub enum CodegenTarget {
    Wasm32,
    Native {
        triple: String,
        cpu: String,
        features: String,
        abi: Option<String>,
    },
}

pub struct SourceMap<'a> {
    pub entry: SourceFile<'a>,
    pub modules: Vec<SourceFile<'a>>,
}

pub struct SourceFile<'a> {
    pub path: String,
    pub text: Option<&'a str>,
    pub span_offset: u32,
}

pub struct CompileUnit<'a> {
    pub name: &'a str,
    pub entry_path: &'a Path,
    pub base_dir: &'a Path,
    /// Hash de fuentes + versión + backend hash.
    pub source_hash: u64,
}
```

### Opciones

```rust
pub struct BackendOptions {
    pub common: CommonOptions,
    pub specific: BackendSpecific,
}

pub struct CommonOptions {
    pub module_name: String,
    pub require_main: bool,
    pub trace_calls: bool,
    pub memory_max_pages: Option<u64>,
    pub opt_level: OptLevel,
    pub debug: DebugInfo,
    pub emit_ir: bool,
    pub output: OutputKind,
}

pub enum BackendSpecific {
    Wasm(WasmOptions),
    Aot(AotOptions),
}

pub struct WasmOptions {
    /// true = tag + try_table (wasmtime); false = wasmi.
    pub exceptions: bool,
}

pub struct AotOptions {
    /// El triple/CPU/features/ABI viven en `CodegenTarget::Native`;
    /// acá van sólo las decisiones de emisión/enlace.
    pub reloc: RelocModel,
    pub code_model: CodeModel,
    /// "cc"/"clang"/"lld-link"/"link.exe"; None = autodetect.
    pub linker: Option<String>,
    pub linker_script: Option<String>,
    pub sysroot: Option<String>,
    /// Runtime nativo (`cls_aot_runtime.lib`/`libcls_aot_runtime.a`). Si es
    /// `None`, se busca `CLS_AOT_RUNTIME_LIB`, junto al ejecutable y en
    /// `target/{debug,release}` (F3).
    pub runtime_lib: Option<String>,
}

pub enum OptLevel { None, Less, Default, Aggressive, Size, SizeMin }
pub enum DebugInfo { None, LineTablesOnly, Full }
pub enum OutputKind { Object, Assembly, LlvmIr, Bitcode, Executable }
pub enum RelocModel { Default, Static, Pic, DynamicNoPic }
pub enum CodeModel { Default, Small, Kernel, Medium, Large }
```

### Host surface

```rust
pub struct HostSurface<'a> {
    pub intrinsics: &'a [HostIntrinsic],
    pub imports: &'a [HostImport],
}

pub struct HostImport {
    pub name: &'static str,          // "print_int", "fs_read_file", ...
    pub params: &'static [AbiType],
    pub ret: Option<AbiType>,
    pub capability: Capability,
}

pub enum AbiType { I32, I64, F32, F64 }
pub enum Capability { Core, Fs, Http, Os, Path, Process, Time, Random, Intrinsic }
```

Esta tabla debe ser la única fuente de nombres/firmas; hoy está duplicada en `HostFn` y en los registros de wasmtime/wasmi.

## 4. Trait

```rust
pub trait BackendCompile: Send + Sync {
    fn id(&self) -> BackendId;
    fn capabilities(&self) -> BackendCapabilities;

    /// Diagnósticos sin generar código.
    fn validate(&self, _req: &BackendRequest<'_>) -> Vec<Diagnostic> {
        Vec::new()
    }

    fn compile(&self, req: &BackendRequest<'_>) -> Result<CompileArtifact, BackendError>;
}
```

Decisiones:

- **Object-safe:** el nodo necesita `&dyn BackendCompile` para elegir en runtime.
- **`&self`, no `&mut self`:** el backend no guarda estado mutable; si necesita caché, usa `Mutex`/`OnceLock` interno.
- **`Send + Sync`:** `clxb` y tests paralelos.
- **`validate` separado:** `clx check --backend=aot` no paga codegen LLVM.
- **Sin tipo asociado de salida:** se usa `enum ArtifactPayload`; evita genéricos en el nodo.
- **F2/F3 implementado:** `AotStackCompile::compile` usa `cls-cir` (AST tipado
  -> CIR verificado) y, con la feature `inkwell`, emite objeto/IR/bitcode/
  assembly. `OutputKind::Executable` enlaza el objeto con `cls-aot-runtime`
  usando `clang` y devuelve los bytes del binario en `NativeArtifact::executable`.
  El `main` CLS se emite como `cls_entry` en ese modo (el `main` C lo define la
  CRT).

```rust
pub struct BackendCapabilities {
    pub artifact: ArtifactKind,
    pub exceptions: bool,
    pub debug_info: bool,
    pub ir: bool,
    pub native_ffi: bool,
    pub state_transfer: bool,
}

pub enum ArtifactKind { Wasm, NativeObject }
```

## 5. Salida

```rust
pub struct CompileArtifact {
    pub backend: BackendId,
    pub abi_version: u32,
    pub exports: Vec<ExportSig>,
    pub metadata: ArtifactMetadata,
    pub payload: ArtifactPayload,
}

pub enum ArtifactPayload {
    Wasm(WasmArtifact),
    Native(NativeArtifact),
}

pub struct WasmArtifact {
    pub bytes: Vec<u8>,
    /// Necesario para el REPL.
    pub string_pool: Vec<String>,
}

pub struct NativeArtifact {
    /// Se emite siempre que el formato de salida lo permita.
    pub object: Vec<u8>,
    pub object_format: ObjectFormat,
    /// Texto LLVM IR si `emit_ir` o `OutputKind::LlvmIr`.
    pub ir: Option<String>,
    /// Bitcode LLVM si `OutputKind::Bitcode` (F2).
    pub bitcode: Option<Vec<u8>>,
    /// Ensamblador nativo si `OutputKind::Assembly` (F2).
    pub assembly: Option<String>,
    /// Ejecutable enlazado si `OutputKind::Executable` (F3).
    pub executable: Option<Vec<u8>>,
    pub symbols: Vec<NativeSymbol>,
    pub has_debug_info: bool,
}

pub enum ObjectFormat { Elf, MachO, Coff }

pub struct ArtifactMetadata {
    pub target: Target,
    pub codegen: CodegenTarget,
    pub source_hash: u64,
    pub backend_hash: u64,
    pub llvm_version: Option<String>,
    pub needs: Vec<String>,
}

pub struct NativeSymbol {
    pub export_name: String,
    pub symbol: String,
    pub kind: SymbolKind,
    pub params: Vec<AbiType>,
    pub ret: Option<AbiType>,
}

pub enum SymbolKind { Entry, Alloc, Function, Global }
```

`ExportSig`/`TypeDesc` se mudan desde `cls-jit/src/compile.rs`:

```rust
#[derive(Debug, Clone, PartialEq)]
pub struct TypeDesc {
    pub kind: i64,
    pub elem: Option<Box<TypeDesc>>,
    pub value: Option<Box<TypeDesc>>,
    pub shape: Vec<(String, TypeDesc)>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ExportSig {
    pub name: String,
    pub params: Vec<i64>,
    pub param_elems: Vec<i64>,
    pub ret: i64,
    pub ret_elem: i64,
    pub param_types: Vec<TypeDesc>,
    pub ret_type: Option<TypeDesc>,
}
```

`cls-jit` los re-exporta para no romper `clxb`.

## 6. Errores

```rust
pub struct BackendError {
    pub backend: BackendId,
    pub kind: BackendErrorKind,
    pub message: String,
    pub span: Option<Span>,
    pub notes: Vec<String>,
}

pub enum BackendErrorKind {
    Unsupported,
    InvalidAst,
    TypeMismatch,
    Codegen,
    Link,
    Io,
}

impl From<BackendError> for cls_core::error::ClsError {
    fn from(e: BackendError) -> Self {
        match e.span {
            Some(span) => cls_core::error::ClsError::compile_at(&e.message, &span),
            None => cls_core::error::ClsError::CompileError(e.message),
        }
    }
}
```

Reglas:

- Todo error de nodo no soportado lleva el span real de la expresión/declaración.
- Nunca `1:1` por defecto (hoy el JIT ancla errores del emisor a `1:1`).
- El typeck sigue produciendo diagnósticos antes del backend.

## 7. Wiring en `cls-jit`

```rust
pub fn compile_source_with(
    backend: &dyn BackendCompile,
    source: &str,
    name: &str,
    base_dir: &Path,
    ctx: &JitContext<'_>,
    opts: &CompileOptions,
) -> ClsResult<CompileArtifact> {
    // 1. lexer/parser/builtins
    // 2. target = Target::parse(opts.target) / Target::host()
    // 3. TypeChecker::with_target(...)  <-- corregir el path actual
    // 4. imports + span_shift + flatten
    // 5. BackendRequest
    // 6. backend.compile(&req)
}

pub fn compile_source(
    source: &str, name: &str, base_dir: &Path,
    ctx: &JitContext<'_>, opts: &CompileOptions,
) -> ClsResult<CompiledModule> {
    let backend = WasmPortableCompile::default();
    let artifact = compile_source_with(&backend, source, name, base_dir, ctx, opts)?;
    CompiledModule::try_from(artifact)
}
```

Wrappers actuales:

- `compile_source`, `compile_file`, `run_jit`, `run_jit_with`, `run_jit_with_opts` delegan en `WasmPortableCompile::default()`.
- `clxb` sigue usando `compile_source`/`CompileOptions`.
- Para AOT, `clx` usa `compile_entry_with(&AotStackCompile, ...)` y `cls-aot-runtime`.

`JitContext` **no** debe ganar un campo `backend`: `clxb` no tiene que construir un backend AOT. El backend es parámetro explícito.

## 8. Wiring de nodos

| Nodo | Backend | Flag |
|---|---|---|
| `clx run` | portable default; AOT opt-in | `--backend wasm\|aot` |
| `clx build` | portable/source default; AOT opt-in | `--backend aot` |
| `clx test` | portable; AOT opcional después | `--backend` |
| `clx repl` | portable (wasmtime) | — |
| `clxr` | portable | — |
| `clxb` | portable | — |
| `clxw` (futuro) | portable only | — |

Selección:

```rust
pub enum BackendChoice { Wasm, Aot }

pub fn run(entry: &str, app_args: &[String], target: Option<&str>, choice: BackendChoice) -> i32 {
    match choice {
        BackendChoice::Wasm => cls_jit::run_jit_with_opts(entry, app_args, target, &ctx, runtime, trace),
        #[cfg(all(feature = "aot", not(target_arch = "wasm32")))]
        BackendChoice::Aot => {
            let backend = cls_backend_aot_stack::AotStackCompile::for_host().unwrap();
            let artifact = cls_jit::compile_entry_with(&backend, entry, &ctx, &opts)?;
            cls_aot_runtime::run_native(artifact, app_args)
        }
    }
}
```

## 9. Feature flags y Cargo

### `cls-backend-aot-stack`

```toml
[features]
default = []
aot = ["dep:inkwell"]

[target.'cfg(not(target_arch = "wasm32"))'.dependencies]
inkwell = { workspace = true, optional = true }
```

```rust
#![cfg(all(feature = "aot", not(target_arch = "wasm32")))]
```

Esto garantiza:

- `cargo build` normal no compila LLVM;
- `cargo build --target wasm32-unknown-unknown` no activa inkwell;
- sólo `cargo build -p clx --features aot` requiere LLVM.

### `nodos/clx`

```toml
[target.'cfg(not(target_arch = "wasm32"))'.dependencies]
cls-backend-aot-stack = { workspace = true, optional = true }
cls-aot-runtime = { workspace = true, optional = true }

[features]
default = []
aot = [
    "dep:cls-backend-aot-stack",
    "dep:cls-aot-runtime",
    "cls-backend-aot-stack/aot",
]
```

### `nodos/clxr`, `nodos/clxb`

No agregan AOT; siguen con `cls-jit` portable.

## 10. Guards de CI

```bash
# El portable no debe arrastrar LLVM
cargo tree -p cls-backend-wasm-portable | rg -i 'inkwell|llvm-sys' && exit 1

# El AOT no debe arrastrar WASM
cargo tree -p cls-backend-aot-stack | rg -i 'wasm-encoder|wasmparser|wasmtime|wasmi|cls-internals' && exit 1

# El nodo browser no debe arrastrar wasmtime ni LLVM
cargo tree -p clxw --target wasm32-unknown-unknown | rg -i 'wasmtime|inkwell|llvm-sys' && exit 1
```

## 11. Compatibilidad

| API actual | Nuevo | Acción |
|---|---|---|
| `cls_jit::compile_source`/`compile_file` | wrapper sobre `WasmPortableCompile` | mismo `CompiledModule` |
| `cls_jit::run_jit*` | wrapper sobre portable | mismo comportamiento |
| `cls_jit::CompileOptions` | se mantiene | AOT agrega `BackendOptions` |
| `cls_jit::ExportSig`/`TypeDesc` | `cls_backend_api::*` + `pub use` | no rompe `clxb` |
| `cls_jit::parse_clx_exports` | backend portable + re-export | no rompe tests |
| `cls_core::backend::wasm::WasmBackend` | `WasmPortableCompile` | breaking; actualizar tests/docs |

## 12. Reglas de diseño

1. El backend no resuelve nombres, no calcula layouts, no elige coerciones y no consulta el AST después de `compile`.
2. Toda decisión semántica vive en CIR o en `cls-runtime-abi`.
3. Un nodo no debe poder activar AOT por accidente: feature explícita y target-specific.
4. El portable nunca depende de wasmtime; la ejecución es responsabilidad de `cls-jit`.
5. El AOT nunca emite WASM; el portable nunca emite objetos.
6. Los errores no soportados siempre tienen span y nunca producen un artefacto inválido.
