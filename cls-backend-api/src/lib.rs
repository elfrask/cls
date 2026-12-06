//! API común para los backends de compilación de CLS.
//!
//! Este crate define el contrato que implementan `WasmPortableCompile` y
//! `AotStackCompile`. No depende de wasmtime, wasmi, inkwell ni de ningún
//! backend concreto: sólo de `cls-core` (AST, tipos, spans y diagnósticos).

#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::path::Path;

use cls_core::error::{ClsError, Diagnostic, Span};
use cls_core::frontend::ast::{Module, Target};
use cls_core::middleware::types::{HostIntrinsic, Type};

pub const BACKEND_API_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BackendId {
    WasmPortable,
    AotStack,
}

impl BackendId {
    pub fn as_str(self) -> &'static str {
        match self {
            BackendId::WasmPortable => "wasm-portable",
            BackendId::AotStack => "aot-stack",
        }
    }
}

/// Alias estable del type map del typeck (`Span -> Type`).
pub type TypeMap = HashMap<Span, Type>;

/// Entrada completa de un backend. Todos los préstamos viven durante `compile`.
pub struct BackendRequest<'a> {
    /// AST fusionado por `flatten_imports`; los spans ya están desplazados.
    pub ast: &'a Module,
    /// Type map producido por el typeck; claves = spans desplazados.
    pub types: &'a TypeMap,
    /// Target CLS para `when`.
    pub target: &'a Target,
    /// Target real de codegen.
    pub codegen: &'a CodegenTarget,
    pub options: &'a BackendOptions,
    /// Funciones host declaradas por el nodo.
    pub host_intrinsics: &'a [HostIntrinsic],
    /// Hash de fuentes + versión + backend hash.
    pub source_hash: u64,
    /// Nombre lógico del módulo (entry o librería).
    pub module_name: &'a str,
    /// Directorio base para resolver recursos del nodo.
    pub base_dir: &'a Path,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodegenTarget {
    Wasm32,
    Native {
        triple: String,
        cpu: String,
        features: String,
        abi: Option<String>,
    },
}

impl CodegenTarget {
    pub fn native(triple: impl Into<String>) -> Self {
        CodegenTarget::Native {
            triple: triple.into(),
            cpu: "generic".to_string(),
            features: String::new(),
            abi: None,
        }
    }

    pub fn is_native(&self) -> bool {
        matches!(self, CodegenTarget::Native { .. })
    }

    pub fn triple(&self) -> Option<&str> {
        match self {
            CodegenTarget::Native { triple, .. } => Some(triple),
            CodegenTarget::Wasm32 => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct BackendOptions {
    pub common: CommonOptions,
    pub specific: BackendSpecific,
}

impl BackendOptions {
    pub fn wasm(exceptions: bool) -> Self {
        Self {
            common: CommonOptions::default(),
            specific: BackendSpecific::Wasm(WasmOptions { exceptions }),
        }
    }

    pub fn aot() -> Self {
        Self {
            common: CommonOptions::default(),
            specific: BackendSpecific::Aot(AotOptions::default()),
        }
    }
}

#[derive(Debug, Clone)]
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

impl Default for CommonOptions {
    fn default() -> Self {
        Self {
            module_name: "module".to_string(),
            require_main: true,
            trace_calls: true,
            memory_max_pages: None,
            opt_level: OptLevel::Default,
            debug: DebugInfo::None,
            emit_ir: false,
            output: OutputKind::Object,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackendSpecific {
    Wasm(WasmOptions),
    Aot(AotOptions),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WasmOptions {
    /// `true` = tag + `try_table` (wasmtime); `false` = wasmi.
    pub exceptions: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AotOptions {
    pub reloc: RelocModel,
    pub code_model: CodeModel,
    pub linker: Option<String>,
    pub linker_script: Option<String>,
    pub sysroot: Option<String>,
    /// Ruta al runtime nativo (`cls_aot_runtime.lib`/`libcls_aot_runtime.a`).
    /// Si es `None`, el link driver busca `CLS_AOT_RUNTIME_LIB`, junto al
    /// ejecutable y en `target/{debug,release}`.
    pub runtime_lib: Option<String>,
}

impl Default for AotOptions {
    fn default() -> Self {
        Self {
            reloc: RelocModel::Default,
            code_model: CodeModel::Default,
            linker: None,
            linker_script: None,
            sysroot: None,
            runtime_lib: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OptLevel {
    None,
    Less,
    Default,
    Aggressive,
    Size,
    SizeMin,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DebugInfo {
    None,
    LineTablesOnly,
    Full,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputKind {
    Object,
    Assembly,
    LlvmIr,
    Bitcode,
    Executable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelocModel {
    Default,
    Static,
    Pic,
    DynamicNoPic,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodeModel {
    Default,
    Small,
    Kernel,
    Medium,
    Large,
}

#[derive(Debug, Clone)]
pub struct CompileUnit<'a> {
    pub name: &'a str,
    pub entry_path: &'a Path,
    pub base_dir: &'a Path,
    pub source_hash: u64,
}

/// Backend de compilación. Es object-safe para permitir `&dyn BackendCompile`.
pub trait BackendCompile: Send + Sync {
    fn id(&self) -> BackendId;

    fn capabilities(&self) -> BackendCapabilities;

    /// Diagnósticos sin generar código (para `clx check --backend=...`).
    fn validate(&self, _req: &BackendRequest<'_>) -> Vec<Diagnostic> {
        Vec::new()
    }

    fn compile(&self, req: &BackendRequest<'_>) -> Result<CompileArtifact, BackendError>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BackendCapabilities {
    pub artifact: ArtifactKind,
    pub exceptions: bool,
    pub debug_info: bool,
    pub ir: bool,
    pub native_ffi: bool,
    pub state_transfer: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArtifactKind {
    Wasm,
    NativeObject,
}

#[derive(Debug, Clone)]
pub struct CompileArtifact {
    pub backend: BackendId,
    pub abi_version: u32,
    pub exports: Vec<ExportSig>,
    pub metadata: ArtifactMetadata,
    pub payload: ArtifactPayload,
}

#[derive(Debug, Clone)]
pub enum ArtifactPayload {
    Wasm(WasmArtifact),
    Native(NativeArtifact),
}

#[derive(Debug, Clone)]
pub struct WasmArtifact {
    pub bytes: Vec<u8>,
    /// String pool final (orden de interning, append-only). Lo usa el REPL.
    pub string_pool: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct NativeArtifact {
    /// Objeto nativo. Se emite siempre que el formato de salida lo permita;
    /// `OutputKind::Bitcode`/`Assembly` agregan los campos específicos abajo.
    pub object: Vec<u8>,
    pub object_format: ObjectFormat,
    /// Texto LLVM IR si `options.common.emit_ir` o `OutputKind::LlvmIr`.
    pub ir: Option<String>,
    /// Bitcode LLVM si `OutputKind::Bitcode`.
    pub bitcode: Option<Vec<u8>>,
    /// Ensamblador nativo si `OutputKind::Assembly`.
    pub assembly: Option<String>,
    /// Ejecutable ya enlazado (objeto + `cls-aot-runtime`) si
    /// `OutputKind::Executable` (F3).
    pub executable: Option<Vec<u8>>,
    pub symbols: Vec<NativeSymbol>,
    pub has_debug_info: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObjectFormat {
    Elf,
    MachO,
    Coff,
}

#[derive(Debug, Clone)]
pub struct ArtifactMetadata {
    pub target: Target,
    pub codegen: CodegenTarget,
    pub source_hash: u64,
    pub backend_hash: u64,
    pub llvm_version: Option<String>,
    /// Imports host que el artefacto referencia.
    pub needs: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct NativeSymbol {
    pub export_name: String,
    pub symbol: String,
    pub kind: SymbolKind,
    pub params: Vec<AbiType>,
    pub ret: Option<AbiType>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SymbolKind {
    Entry,
    Alloc,
    Function,
    Global,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AbiType {
    I32,
    I64,
    F32,
    F64,
}

/// Firma de un export para el host (compatibilidad con `clx:exports` y `clxb`).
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

#[derive(Debug, Clone, PartialEq)]
pub struct TypeDesc {
    pub kind: i64,
    pub elem: Option<Box<TypeDesc>>,
    pub value: Option<Box<TypeDesc>>,
    pub shape: Vec<(String, TypeDesc)>,
}

#[derive(Debug, Clone)]
pub struct BackendError {
    pub backend: BackendId,
    pub kind: BackendErrorKind,
    pub message: String,
    pub span: Option<Span>,
    pub notes: Vec<String>,
}

impl BackendError {
    pub fn unsupported(backend: BackendId, message: impl Into<String>, span: Option<Span>) -> Self {
        Self {
            backend,
            kind: BackendErrorKind::Unsupported,
            message: message.into(),
            span,
            notes: Vec::new(),
        }
    }

    pub fn codegen(backend: BackendId, message: impl Into<String>, span: Option<Span>) -> Self {
        Self {
            backend,
            kind: BackendErrorKind::Codegen,
            message: message.into(),
            span,
            notes: Vec::new(),
        }
    }

    pub fn with_note(mut self, note: impl Into<String>) -> Self {
        self.notes.push(note.into());
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendErrorKind {
    Unsupported,
    InvalidAst,
    TypeMismatch,
    Codegen,
    Link,
    Io,
}

impl From<BackendError> for ClsError {
    fn from(e: BackendError) -> Self {
        match e.span {
            Some(span) => ClsError::compile_at(&e.message, &span),
            None => ClsError::CompileError(e.message),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Dummy;

    impl BackendCompile for Dummy {
        fn id(&self) -> BackendId {
            BackendId::WasmPortable
        }

        fn capabilities(&self) -> BackendCapabilities {
            BackendCapabilities {
                artifact: ArtifactKind::Wasm,
                exceptions: true,
                debug_info: false,
                ir: false,
                native_ffi: true,
                state_transfer: true,
            }
        }

        fn compile(&self, _req: &BackendRequest<'_>) -> Result<CompileArtifact, BackendError> {
            Err(BackendError::unsupported(
                BackendId::WasmPortable,
                "dummy",
                None,
            ))
        }
    }

    #[test]
    fn trait_is_object_safe() {
        let backend: Box<dyn BackendCompile> = Box::new(Dummy);
        assert_eq!(backend.id(), BackendId::WasmPortable);
        assert_eq!(backend.capabilities().artifact, ArtifactKind::Wasm);
    }

    #[test]
    fn error_converts_to_cls_error() {
        let span = Span::new(2, 3, 2, 8);
        let err = BackendError::unsupported(BackendId::AotStack, "no soportado", Some(span));
        let cls: ClsError = err.into();
        assert!(matches!(cls, ClsError::CompileErrorAt(_, _)));
    }
}
