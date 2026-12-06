//! Backend AOT nativo de CLS sobre LLVM.
//!
//! Este crate implementa el contrato [`BackendCompile`] para
//! [`BackendId::AotStack`]. F2 cubre el **subset escalar** y F3 agrega la
//! ejecución nativa:
//!
//! * detección del toolchain LLVM vía [`cls_toolchain`];
//! * estado accionable ([`AotStatus`]) y validación previa ([`BackendCompile::validate`]);
//! * lowering AST tipado → CIR ([`cls_cir`]);
//! * codegen CIR → LLVM IR → objeto nativo con inkwell (feature `inkwell`);
//! * link con [`link`] + `cls-aot-runtime` → `OutputKind::Executable`;
//! * salidas `Object`, `LlvmIr`, `Bitcode`, `Assembly` y `Executable`.
//!
//! Sin la feature `inkwell`, [`BackendCompile::compile`] devuelve un error
//! accionable: el build portable no enlaza LLVM.
//!
//! # inkwell
//!
//! La integración con inkwell vive detrás de la feature `inkwell` y de la
//! dependencia opcional `inkwell 0.11.0` (`llvm23-1`). El build por defecto no
//! la toca. Para habilitarla hace falta un **SDK** LLVM completo (no alcanza con
//! el instalador oficial de Windows, que sólo trae clang/lld):
//!
//! ```text
//! cargo test --features inkwell
//! ```
//!
//! con `LLVM_SYS_231_PREFIX` apuntando al prefijo del SDK (por ejemplo
//! `~/.cls/toolchains/llvm-23.1.6`). Ver `README.md`.

#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};

use cls_backend_api::{
    ArtifactKind, BackendCapabilities, BackendCompile, BackendError, BackendId, BackendRequest,
    CompileArtifact,
};
use cls_core::error::Diagnostic;
use cls_toolchain::LlvmInstallation;

#[cfg(feature = "inkwell")]
mod codegen;
pub mod link;

/// Estado consolidado del stack LLVM disponible para AOT.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AotStatus {
    /// Hay clang o lld-link: se pueden compilar/enlazar objetos nativos.
    pub toolchain_ready: bool,
    /// Hay llvm-config, headers y librerías enlazables.
    pub sdk_ready: bool,
    /// El SDK además tiene los headers C++ que inkwell necesita.
    pub inkwell_ready: bool,
    /// Componentes faltantes para un SDK completo (vacío si `sdk_ready`).
    pub missing: Vec<String>,
    /// Versión detectada de LLVM (`clang --version` / `llvm-config --version`).
    pub version: Option<String>,
    /// Prefijo de la instalación detectada.
    pub prefix: Option<PathBuf>,
}

/// Backend AOT basado en LLVM.
///
/// `toolchain` es el resultado del probe (puede ser `None`), y
/// `prefer_inkwell` indica si el backend intentará usar inkwell cuando el SDK
/// esté completo. Hoy `compile` todavía no usa ninguno de los dos: la F1 sólo
/// valida y reporta estado.
pub struct AotStackCompile {
    pub toolchain: Option<LlvmInstallation>,
    pub prefer_inkwell: bool,
}

impl AotStackCompile {
    /// Detecta el mejor LLVM del host con [`cls_toolchain::probe`].
    ///
    /// `prefer_inkwell` se activa únicamente si el SDK tiene los headers C++
    /// requeridos por inkwell.
    pub fn for_host() -> Self {
        let toolchain = cls_toolchain::probe().found;
        let prefer_inkwell = toolchain.as_ref().is_some_and(cls_toolchain::inkwell_ready);
        Self {
            toolchain,
            prefer_inkwell,
        }
    }

    /// Sondea un prefijo LLVM concreto (equivalente a `--llvm-prefix`).
    ///
    /// Si el prefijo no existe o no parece una instalación LLVM, el backend
    /// queda sin toolchain en lugar de fallar.
    pub fn with_prefix(prefix: &Path) -> Self {
        let toolchain = cls_toolchain::probe_prefix(prefix);
        let prefer_inkwell = toolchain.as_ref().is_some_and(cls_toolchain::inkwell_ready);
        Self {
            toolchain,
            prefer_inkwell,
        }
    }

    /// Estado del toolchain/SDK/inkwell, listo para mostrar en `clx`.
    pub fn status(&self) -> AotStatus {
        match &self.toolchain {
            Some(installation) => AotStatus {
                toolchain_ready: cls_toolchain::toolchain_ready(installation),
                sdk_ready: cls_toolchain::sdk_ready(installation),
                inkwell_ready: cls_toolchain::inkwell_ready(installation),
                missing: cls_toolchain::missing_components(installation),
                version: installation.version.clone(),
                prefix: Some(installation.prefix.clone()),
            },
            None => AotStatus {
                toolchain_ready: false,
                sdk_ready: false,
                inkwell_ready: false,
                missing: vec![
                    "instalación LLVM (clang/lld-link, llvm-config, headers y librerías)"
                        .to_owned(),
                ],
                version: None,
                prefix: None,
            },
        }
    }

    /// Versión detectada de LLVM, si hay toolchain.
    pub fn llvm_version(&self) -> Option<&str> {
        self.toolchain
            .as_ref()
            .and_then(|installation| installation.version.as_deref())
    }
}

impl BackendCompile for AotStackCompile {
    fn id(&self) -> BackendId {
        BackendId::AotStack
    }

    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities {
            artifact: ArtifactKind::NativeObject,
            // Todavía no hay lowering de excepciones para AOT.
            exceptions: false,
            // DWARF/CodeView desde los spans de CLS queda para F4/F5.
            debug_info: false,
            ir: true,
            native_ffi: true,
            state_transfer: false,
        }
    }

    fn validate(&self, req: &BackendRequest<'_>) -> Vec<Diagnostic> {
        let mut diagnostics = Vec::new();
        let span = req.ast.span;

        if !req.codegen.is_native() {
            diagnostics.push(Diagnostic::error(
                "el backend aot-stack sólo genera código nativo; se recibió \
                 CodegenTarget::Wasm32 (usá el backend wasm-portable)",
                span,
            ));
        }

        match &self.toolchain {
            None => diagnostics.push(Diagnostic::error(
                "LLVM no encontrado: instalá un toolchain LLVM (clang/lld-link) o \
                 configurá LLVM_SYS_231_PREFIX con un SDK completo",
                span,
            )),
            Some(installation) => {
                if !cls_toolchain::toolchain_ready(installation) {
                    diagnostics.push(Diagnostic::error(
                        "toolchain LLVM incompleto: falta clang o lld-link para compilar \
                         objetos nativos",
                        span,
                    ));
                }
                if !cls_toolchain::sdk_ready(installation) {
                    let missing = cls_toolchain::missing_components(installation);
                    let detail = if missing.is_empty() {
                        "componentes no detectados".to_owned()
                    } else {
                        missing.join(", ")
                    };
                    diagnostics.push(Diagnostic::error(
                        &format!("SDK LLVM incompleto: falta {detail}"),
                        span,
                    ));
                }
            }
        }

        if self.prefer_inkwell
            && !self
                .toolchain
                .as_ref()
                .is_some_and(cls_toolchain::inkwell_ready)
        {
            diagnostics.push(Diagnostic::error(
                "inkwell solicitado pero el SDK LLVM no está listo: hacen falta \
                 llvm-config, headers C++ completos (include/llvm/IR/Module.h) y \
                 librerías enlazables",
                span,
            ));
        }

        // El lowering CIR no necesita LLVM: permite que `clx check --backend=aot`
        // reporte features fuera de F2 antes de pagar el codegen.
        if !req.ast.statements.is_empty() {
            let options = cls_cir::LowerOptions {
                require_main: req.options.common.require_main,
                module_name: req.module_name.to_owned(),
            };
            if let Err(error) = cls_cir::lower_module(req.ast, req.types, req.target, &options) {
                diagnostics.push(Diagnostic::error(
                    &error.message,
                    error.span.unwrap_or(span),
                ));
            }
        }

        diagnostics
    }

    fn compile(&self, req: &BackendRequest<'_>) -> Result<CompileArtifact, BackendError> {
        #[cfg(feature = "inkwell")]
        {
            return codegen::compile_native(self, req);
        }

        #[cfg(not(feature = "inkwell"))]
        {
            let _ = req;
            Err(BackendError::unsupported(
                BackendId::AotStack,
                "AOT requiere compilar con `--features inkwell` y un SDK LLVM; \
                 el build portable no enlaza LLVM",
                None,
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(not(feature = "inkwell"))]
    use cls_backend_api::BackendErrorKind;
    use cls_backend_api::{BackendOptions, CodegenTarget, TypeMap};
    use cls_core::config::types::TypesConfig;
    use cls_core::error::Span;
    use cls_core::frontend::ast::{Module, Target};
    use cls_core::frontend::builtins::inject_builtins;
    use cls_core::frontend::{Lexer, Parser};
    use cls_core::middleware::TypeChecker;
    use cls_toolchain::DetectionSource;

    struct Fixture {
        ast: Module,
        types: TypeMap,
        target: Target,
        codegen: CodegenTarget,
        options: BackendOptions,
    }

    impl Fixture {
        fn new(codegen: CodegenTarget) -> Self {
            Self {
                ast: Module {
                    statements: Vec::new(),
                    span: Span::new(1, 1, 1, 1),
                },
                types: TypeMap::new(),
                target: Target::host(),
                codegen,
                options: BackendOptions::aot(),
            }
        }

        fn request(&self) -> BackendRequest<'_> {
            BackendRequest {
                ast: &self.ast,
                types: &self.types,
                target: &self.target,
                codegen: &self.codegen,
                options: &self.options,
                host_intrinsics: &[],
                source_hash: 0,
                module_name: "aot-stack-test",
                base_dir: Path::new("."),
            }
        }
    }

    /// Instalación LLVM sintética: no toca el disco ni ejecuta herramientas.
    fn fake_installation(sdk: bool, cxx_headers: bool) -> LlvmInstallation {
        let prefix = PathBuf::from("fake-llvm-23.1.6");
        LlvmInstallation {
            bin_dir: prefix.join("bin"),
            prefix,
            llvm_config: sdk.then(|| PathBuf::from("llvm-config")),
            clang: Some(PathBuf::from("clang")),
            lld_link: Some(PathBuf::from("lld-link")),
            version: Some("23.1.6".to_owned()),
            host_target: Some("x86_64-pc-windows-msvc".to_owned()),
            targets_built: Vec::new(),
            has_headers: sdk,
            has_static_libs: sdk,
            has_llvm_c_dll: false,
            has_llvm_c_lib: false,
            source: DetectionSource::Manual,
            include_dir: None,
            lib_dir: None,
            has_llvm_ir_headers: cxx_headers,
            has_llvm_c_headers: sdk,
            reported_prefix: None,
        }
    }

    fn backend(toolchain: Option<LlvmInstallation>, prefer_inkwell: bool) -> AotStackCompile {
        AotStackCompile {
            toolchain,
            prefer_inkwell,
        }
    }

    fn native_target() -> CodegenTarget {
        CodegenTarget::native(if cfg!(windows) {
            "x86_64-pc-windows-msvc"
        } else if cfg!(target_os = "macos") {
            "aarch64-apple-darwin"
        } else {
            "x86_64-unknown-linux-gnu"
        })
    }

    #[test]
    fn id_and_capabilities_match_the_aot_plan() {
        let backend = backend(None, false);
        assert_eq!(backend.id(), BackendId::AotStack);
        assert_eq!(
            backend.capabilities(),
            BackendCapabilities {
                artifact: ArtifactKind::NativeObject,
                exceptions: false,
                debug_info: false,
                ir: true,
                native_ffi: true,
                state_transfer: false,
            }
        );
    }

    #[test]
    fn validate_rejects_non_native_codegen() {
        let fixture = Fixture::new(CodegenTarget::Wasm32);
        // Un toolchain completo aísla el diagnóstico de codegen.
        let backend = backend(Some(fake_installation(true, true)), false);
        let diagnostics = backend.validate(&fixture.request());
        assert_eq!(diagnostics.len(), 1, "{diagnostics:#?}");
        assert!(diagnostics[0].message.contains("nativo"));
        assert!(diagnostics[0].message.contains("wasm-portable"));
    }

    fn typecheck(source: &str) -> (Module, TypeMap) {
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

    #[test]
    fn validate_reports_unsupported_features_without_llvm() {
        let (ast, types) =
            typecheck("function main(args: String[]) -> int { var s = \"hola\"; return 0; };");
        let fixture = Fixture {
            ast,
            types,
            target: Target::host(),
            codegen: native_target(),
            options: BackendOptions::aot(),
        };
        let backend = backend(Some(fake_installation(true, true)), false);
        let diagnostics = backend.validate(&fixture.request());
        assert!(
            diagnostics
                .iter()
                .any(|diagnostic| diagnostic.message.contains("string")),
            "{diagnostics:#?}"
        );
    }

    #[test]
    fn validate_reports_missing_toolchain_without_panicking() {
        let fixture = Fixture::new(native_target());
        let diagnostics = backend(None, false).validate(&fixture.request());
        assert!(diagnostics
            .iter()
            .any(|diagnostic| diagnostic.message.contains("LLVM no encontrado")));
    }

    #[test]
    fn validate_reports_incomplete_sdk_and_missing_components() {
        let fixture = Fixture::new(native_target());
        let diagnostics =
            backend(Some(fake_installation(false, false)), false).validate(&fixture.request());
        assert_eq!(diagnostics.len(), 1, "{diagnostics:#?}");
        assert!(diagnostics[0]
            .message
            .contains("SDK LLVM incompleto: falta"));
        assert!(diagnostics[0].message.contains("llvm-config"));
        assert!(diagnostics[0].message.contains("libLLVM"));
    }

    #[test]
    fn validate_reports_inkwell_unavailable() {
        let fixture = Fixture::new(native_target());
        // SDK listo para LLVM-C pero sin headers C++: sdk_ready = true,
        // inkwell_ready = false.
        let diagnostics =
            backend(Some(fake_installation(true, false)), true).validate(&fixture.request());
        assert_eq!(diagnostics.len(), 1, "{diagnostics:#?}");
        assert!(diagnostics[0].message.contains("inkwell"));
        assert!(diagnostics[0].message.contains("llvm/IR/Module.h"));
    }

    #[test]
    fn status_and_version_reflect_a_complete_sdk() {
        let backend = backend(Some(fake_installation(true, true)), true);
        let status = backend.status();
        assert!(status.toolchain_ready);
        assert!(status.sdk_ready);
        assert!(status.inkwell_ready);
        assert!(status.missing.is_empty());
        assert_eq!(status.version.as_deref(), Some("23.1.6"));
        assert_eq!(status.prefix, Some(PathBuf::from("fake-llvm-23.1.6")));
        assert_eq!(backend.llvm_version(), Some("23.1.6"));
    }

    #[test]
    fn status_without_toolchain_is_all_false() {
        let backend = backend(None, false);
        let status = backend.status();
        assert!(!status.toolchain_ready);
        assert!(!status.sdk_ready);
        assert!(!status.inkwell_ready);
        assert!(!status.missing.is_empty());
        assert!(status.version.is_none());
        assert!(status.prefix.is_none());
        assert_eq!(backend.llvm_version(), None);
    }

    #[cfg(not(feature = "inkwell"))]
    #[test]
    fn compile_without_inkwell_returns_an_actionable_error() {
        let fixture = Fixture::new(native_target());
        let outcome =
            backend(Some(fake_installation(true, true)), false).compile(&fixture.request());
        let error = match outcome {
            Ok(_) => panic!("sin inkwell no debe generar artefactos"),
            Err(error) => error,
        };
        assert_eq!(error.backend, BackendId::AotStack);
        assert_eq!(error.kind, BackendErrorKind::Unsupported);
        assert!(error.message.contains("--features inkwell"));
        assert!(error.message.contains("SDK LLVM"));
    }

    #[test]
    fn with_prefix_on_a_missing_directory_has_no_toolchain() {
        let missing = std::env::temp_dir().join(format!(
            "cls-aot-stack-missing-prefix-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0)
        ));
        let backend = AotStackCompile::with_prefix(&missing);
        assert!(backend.toolchain.is_none());
        assert!(!backend.prefer_inkwell);
        assert!(backend
            .status()
            .missing
            .iter()
            .any(|component| component.contains("LLVM")));
    }

    #[test]
    fn for_host_probes_without_panicking() {
        let backend = AotStackCompile::for_host();
        let status = backend.status();
        assert_eq!(backend.id(), BackendId::AotStack);
        assert_eq!(status.prefix.is_some(), backend.toolchain.is_some());
        assert_eq!(status.version, backend.llvm_version().map(str::to_owned));
    }
}
