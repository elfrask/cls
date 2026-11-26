//! Backend WASM portable de CLS.
//!
//! Implementa [`BackendCompile`] envolviendo el emisor WASM de
//! `cls-core` (`WasmBackend`). No depende de wasmtime, wasmi, inkwell ni
//! cls-jit: sólo produce el binario `.wasm` y su string pool; la ejecución es
//! responsabilidad del host.
//!
//! El backend es portable en el sentido de que el mismo artefacto puede
//! ejecutarse tanto en wasmtime (con exception-handling) como en wasmi (sin
//! él). El modo se elige con [`WasmPortableCompile::for_wasmtime`] y
//! [`WasmPortableCompile::for_wasmi`].

#![forbid(unsafe_code)]

use cls_backend_api::{
    ArtifactKind, ArtifactMetadata, ArtifactPayload, BackendCapabilities, BackendCompile,
    BackendError, BackendId, BackendRequest, BackendSpecific, CodegenTarget, CompileArtifact,
    WasmArtifact, BACKEND_API_VERSION,
};
use cls_core::backend::wasm::{WasmBackend, WasmBackendOptions};
use cls_core::error::{Diagnostic, Span};

/// Span usado en diagnósticos de `validate`, que ocurren antes de tener una
/// expresión concreta a la que anclar el error.
fn validation_span() -> Span {
    Span::new(1, 1, 1, 1)
}

/// Backend WASM portable.
///
/// Los flags de instancia se combinan con los de [`BackendRequest::options`]
/// tomando la restricción más fuerte (ver [`BackendCompile::compile`]):
///
/// - `exceptions`: el backend debe soportarlas Y el nodo debe pedirlas.
/// - `require_main` / `trace_calls`: ambas partes deben habilitarlos.
/// - `memory_max_pages`: el menor de los límites configurados.
#[derive(Debug, Clone)]
pub struct WasmPortableCompile {
    /// `true` = emite tag de excepción CLS + `try_table`/`throw` (wasmtime).
    /// `false` = sin exception-handling (wasmi / navegador).
    pub exceptions: bool,
    /// `true` = el módulo debe tener `main(args: String[])`.
    pub require_main: bool,
    /// `true` = shadow call stack para el trace de errores en runtime.
    pub trace_calls: bool,
    /// Máximo de la memoria lineal WASM en páginas de 64 KiB.
    pub memory_max_pages: Option<u64>,
}

impl Default for WasmPortableCompile {
    fn default() -> Self {
        Self {
            exceptions: true,
            require_main: true,
            trace_calls: true,
            memory_max_pages: None,
        }
    }
}

impl WasmPortableCompile {
    /// Configuración para wasmtime: exception-handling habilitado.
    pub fn for_wasmtime() -> Self {
        Self {
            exceptions: true,
            ..Self::default()
        }
    }

    /// Configuración para wasmi: sin exception-handling.
    pub fn for_wasmi() -> Self {
        Self {
            exceptions: false,
            ..Self::default()
        }
    }
}

/// Valida las partes del request que no dependen del AST.
///
/// Se expone por separado para poder testear `validate` sin construir un
/// [`BackendRequest`] completo.
pub fn validate_codegen(codegen: &CodegenTarget, specific: &BackendSpecific) -> Vec<Diagnostic> {
    let mut diagnostics = Vec::new();

    if !matches!(codegen, CodegenTarget::Wasm32) {
        let detail = match codegen.triple() {
            Some(triple) => format!("native:{triple}"),
            None => "native".to_string(),
        };
        diagnostics.push(Diagnostic::error(
            &format!(
                "el backend wasm-portable sólo compila a wasm32 (codegen recibido: {detail}); \
                 usá el backend aot-stack para targets nativos"
            ),
            validation_span(),
        ));
    }

    if !matches!(specific, BackendSpecific::Wasm(_)) {
        diagnostics.push(Diagnostic::error(
            "el backend wasm-portable requiere BackendSpecific::Wasm en options.specific \
             (se recibió BackendSpecific::Aot)",
            validation_span(),
        ));
    }

    diagnostics
}

impl BackendCompile for WasmPortableCompile {
    fn id(&self) -> BackendId {
        BackendId::WasmPortable
    }

    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities {
            artifact: ArtifactKind::Wasm,
            exceptions: self.exceptions,
            debug_info: false,
            ir: false,
            // Sin FFI nativo: el host se comunica por imports `env.*`.
            native_ffi: false,
            // El string pool permite transferir estado entre instancias (REPL).
            state_transfer: true,
        }
    }

    fn validate(&self, req: &BackendRequest<'_>) -> Vec<Diagnostic> {
        validate_codegen(req.codegen, &req.options.specific)
    }

    fn compile(&self, req: &BackendRequest<'_>) -> Result<CompileArtifact, BackendError> {
        // El nodo pide un runtime concreto vía BackendSpecific::Wasm; el backend
        // además impone su propio modo (p. ej. for_wasmi nunca emite tags de
        // excepción). La restricción más fuerte gana.
        let requested_exceptions = match &req.options.specific {
            BackendSpecific::Wasm(opts) => opts.exceptions,
            BackendSpecific::Aot(_) => true,
        };
        let common = &req.options.common;
        let options = WasmBackendOptions {
            exceptions: self.exceptions && requested_exceptions,
            require_main: self.require_main && common.require_main,
            intrinsics: req.host_intrinsics.to_vec(),
            trace_calls: self.trace_calls && common.trace_calls,
            memory_max_pages: match (self.memory_max_pages, common.memory_max_pages) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (Some(a), None) => Some(a),
                (None, Some(b)) => Some(b),
                (None, None) => None,
            },
        };

        let backend = WasmBackend::with_options(req.types, req.target.clone(), options);
        let (bytes, string_pool) = backend
            .emit_with_pool(req.ast)
            .map_err(|e| BackendError::codegen(BackendId::WasmPortable, e.to_string(), None))?;

        Ok(CompileArtifact {
            backend: BackendId::WasmPortable,
            abi_version: BACKEND_API_VERSION,
            // TODO(AOT-3): derivar las firmas de la sección custom `clx:exports`.
            exports: Vec::new(),
            metadata: ArtifactMetadata {
                target: req.target.clone(),
                codegen: req.codegen.clone(),
                source_hash: req.source_hash,
                backend_hash: 0,
                llvm_version: None,
                needs: Vec::new(),
            },
            payload: ArtifactPayload::Wasm(WasmArtifact { bytes, string_pool }),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cls_backend_api::BackendOptions;
    use cls_core::config::types::TypesConfig;
    use cls_core::frontend::ast::{Module, Target};
    use cls_core::frontend::builtins::inject_builtins;
    use cls_core::frontend::{Lexer, Parser};
    use cls_core::middleware::TypeChecker;
    use std::path::Path;

    fn typecheck(source: &str) -> (Module, TypeChecker) {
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
        (module, checker)
    }

    #[test]
    fn defaults_id_and_capabilities() {
        let backend = WasmPortableCompile::default();
        assert!(backend.exceptions);
        assert!(backend.require_main);
        assert!(backend.trace_calls);
        assert_eq!(backend.memory_max_pages, None);

        assert_eq!(backend.id(), BackendId::WasmPortable);
        let caps = backend.capabilities();
        assert_eq!(caps.artifact, ArtifactKind::Wasm);
        assert!(caps.exceptions);
        assert!(!caps.debug_info);
        assert!(!caps.ir);
        assert!(!caps.native_ffi);
        assert!(caps.state_transfer);
    }

    #[test]
    fn runtime_constructors_set_exceptions() {
        assert!(WasmPortableCompile::for_wasmtime().exceptions);
        assert!(!WasmPortableCompile::for_wasmi().exceptions);
        // El resto de la configuración no cambia.
        let wasmi = WasmPortableCompile::for_wasmi();
        assert!(wasmi.require_main);
        assert!(wasmi.trace_calls);
        assert_eq!(wasmi.memory_max_pages, None);
    }

    #[test]
    fn validate_accepts_wasm32_wasm() {
        let diagnostics = validate_codegen(
            &CodegenTarget::Wasm32,
            &BackendSpecific::Wasm(cls_backend_api::WasmOptions { exceptions: true }),
        );
        assert!(diagnostics.is_empty(), "diagnósticos: {diagnostics:?}");
    }

    #[test]
    fn validate_rejects_native_codegen() {
        let diagnostics = validate_codegen(
            &CodegenTarget::native("x86_64-pc-windows-msvc"),
            &BackendSpecific::Wasm(cls_backend_api::WasmOptions { exceptions: true }),
        );
        assert_eq!(diagnostics.len(), 1);
        assert!(diagnostics[0].message.contains("wasm32"));
        assert!(diagnostics[0].message.contains("x86_64-pc-windows-msvc"));
    }

    #[test]
    fn validate_rejects_aot_specific() {
        let diagnostics = validate_codegen(
            &CodegenTarget::Wasm32,
            &BackendSpecific::Aot(cls_backend_api::AotOptions::default()),
        );
        assert_eq!(diagnostics.len(), 1);
        assert!(diagnostics[0].message.contains("BackendSpecific::Wasm"));
    }

    #[test]
    fn compile_minimal_module_emits_wasm() {
        let source = "function main(args: String[]) -> int { return 0; };";
        let (module, checker) = typecheck(source);

        let target = Target::host();
        let codegen = CodegenTarget::Wasm32;
        let options = BackendOptions::wasm(true);
        let req = BackendRequest {
            ast: &module,
            types: checker.type_map(),
            target: &target,
            codegen: &codegen,
            options: &options,
            host_intrinsics: &[],
            source_hash: 0xDEAD_BEEF,
            module_name: "test",
            base_dir: Path::new("."),
        };

        let backend = WasmPortableCompile::default();
        assert!(backend.validate(&req).is_empty());

        let artifact = backend.compile(&req).expect("compila el módulo mínimo");
        assert_eq!(artifact.backend, BackendId::WasmPortable);
        assert_eq!(artifact.abi_version, BACKEND_API_VERSION);
        assert!(artifact.exports.is_empty());
        assert_eq!(artifact.metadata.source_hash, 0xDEAD_BEEF);
        assert_eq!(artifact.metadata.codegen, CodegenTarget::Wasm32);
        assert_eq!(artifact.metadata.target, target);
        assert_eq!(artifact.metadata.backend_hash, 0);
        assert!(artifact.metadata.llvm_version.is_none());
        assert!(artifact.metadata.needs.is_empty());

        match artifact.payload {
            ArtifactPayload::Wasm(wasm) => {
                assert!(wasm.bytes.len() > 8);
                assert_eq!(&wasm.bytes[..4], b"\0asm", "magic WASM inválido");
                // El pool es append-only; puede estar vacío si no hay strings.
                let _ = wasm.string_pool;
            }
            ArtifactPayload::Native(_) => panic!("el backend portable no emite nativos"),
        }
    }

    #[test]
    fn compile_is_object_safe() {
        let backend: Box<dyn BackendCompile> = Box::new(WasmPortableCompile::for_wasmi());
        assert_eq!(backend.id(), BackendId::WasmPortable);
    }
}
