//! `clx setup` — prepara el toolchain nativo (LLVM/inkwell).
//!
//! Uso:
//!   clx setup llvm                 Detectar LLVM y mostrar el diagnóstico
//!   clx setup llvm --json          Igual, en JSON
//!   clx setup llvm --install       Descargar e instalar un SDK LLVM
//!   clx setup llvm --dry-run       Mostrar el plan de descarga sin descargar
//!   clx setup llvm --require-sdk   Exit 1 si el SDK de desarrollo no está listo
//!
//! La detección vive en `cls-toolchain` y cubre Windows, Linux y macOS.

use std::io::{self, Write};
use std::path::PathBuf;

use cls_backend_aot_stack::AotStackCompile;
use cls_toolchain::{
    current_arch, current_os, default_install_root, inkwell_ready, install, missing_components,
    plan_install, probe, probe_prefix, sdk_ready, toolchain_ready, InstallRequest,
    LlvmInstallation, RECOMMENDED_LLVM_VERSION,
};

const USAGE: &str = "\
Uso: clx setup llvm [opciones]

Opciones:
  --version <v>    Versión de LLVM (default: 23.1.6)
  --prefix <dir>   Detectar una instalación concreta
  --install        Descargar e instalar el SDK LLVM
  --dest <dir>     Directorio destino (default: ~/.cls/toolchains)
  --dry-run        Mostrar el plan de instalación sin descargar
  --yes, -y        No pedir confirmación
  --json           Salida JSON
  --require-sdk    Exit 1 si falta el SDK de desarrollo (llvm-config/headers/libs)
  -h, --help       Esta ayuda
";

pub fn execute(args: &[String]) -> i32 {
    if args.first().map(|s| s.as_str()) == Some("aot") {
        let json = args.iter().any(|a| a == "--json");
        return run_aot_status(json);
    }

    let mut version = RECOMMENDED_LLVM_VERSION.to_string();
    let mut prefix: Option<PathBuf> = None;
    let mut dest: Option<PathBuf> = None;
    let mut do_install = false;
    let mut dry_run = false;
    let mut yes = false;
    let mut json = false;
    let mut require_sdk = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "llvm" | "aot" => {}
            "--version" => {
                i += 1;
                match args.get(i) {
                    Some(v) => version = v.clone(),
                    None => {
                        eprintln!("Error: --version requiere un valor");
                        return 2;
                    }
                }
            }
            "--prefix" => {
                i += 1;
                match args.get(i) {
                    Some(p) => prefix = Some(PathBuf::from(p)),
                    None => {
                        eprintln!("Error: --prefix requiere un directorio");
                        return 2;
                    }
                }
            }
            "--dest" => {
                i += 1;
                match args.get(i) {
                    Some(p) => dest = Some(PathBuf::from(p)),
                    None => {
                        eprintln!("Error: --dest requiere un directorio");
                        return 2;
                    }
                }
            }
            "--install" | "--download" => do_install = true,
            "--dry-run" => dry_run = true,
            "--yes" | "-y" => yes = true,
            "--json" => json = true,
            "--require-sdk" => require_sdk = true,
            "-h" | "--help" => {
                print!("{}", USAGE);
                return 0;
            }
            other => {
                eprintln!("Error: opción desconocida '{}'", other);
                print!("{}", USAGE);
                return 2;
            }
        }
        i += 1;
    }

    let current = match &prefix {
        Some(p) => probe_prefix(p),
        None => probe().found,
    };

    if json && !do_install {
        let probe = match &prefix {
            Some(p) => serde_json::json!({
                "requested_prefix": p,
                "found": current,
            }),
            None => serde_json::to_value(probe()).unwrap_or(serde_json::Value::Null),
        };
        println!(
            "{}",
            serde_json::to_string_pretty(&probe).unwrap_or_default()
        );
        return exit_for(&current, require_sdk);
    }

    if do_install {
        // `--prefix` también sirve como destino de instalación cuando no se
        // especificó `--dest` (es el prefijo donde quedará el SDK).
        let install_dest = dest.or_else(|| prefix.clone());
        return run_install(&version, install_dest, dry_run, yes, json, require_sdk);
    }

    print_report(current.as_ref(), &version);
    exit_for(&current, require_sdk)
}

fn run_aot_status(json: bool) -> i32 {
    let backend = AotStackCompile::for_host();
    let status = backend.status();

    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&aot_status_json(&status)).unwrap_or_default()
        );
        return if status.inkwell_ready { 0 } else { 1 };
    }

    println!("CLS setup — AOT");
    println!(
        "  prefijo LLVM: {}",
        status
            .prefix
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "no encontrado".to_string())
    );
    println!(
        "  versión LLVM: {}",
        status.version.as_deref().unwrap_or("desconocida")
    );
    println!("  toolchain:    {}", yes_no(status.toolchain_ready));
    println!("  SDK:          {}", yes_no(status.sdk_ready));
    println!("  inkwell:      {}", yes_no(status.inkwell_ready));
    if !status.missing.is_empty() {
        println!("  falta:");
        for m in &status.missing {
            println!("    - {}", m);
        }
    }
    println!();
    println!("  Nota: F1 completó API, toolchain y spike inkwell; el codegen CIR");
    println!("  todavía está pendiente. El JIT/wasmtime sigue siendo el backend estable.");
    println!("  Para ejecutar binarios AOT en Windows, LLVM-C.dll debe estar en PATH");
    println!("  o junto al ejecutable (el build de tests lo copia automáticamente).");
    if status.inkwell_ready {
        0
    } else {
        1
    }
}

fn aot_status_json(status: &cls_backend_aot_stack::AotStatus) -> serde_json::Value {
    serde_json::json!({
        "backend": "aot-stack",
        "stage": "F1",
        "prefix": status.prefix,
        "version": status.version,
        "toolchain_ready": status.toolchain_ready,
        "sdk_ready": status.sdk_ready,
        "inkwell_ready": status.inkwell_ready,
        "missing": status.missing,
    })
}

fn run_install(
    version: &str,
    dest: Option<PathBuf>,
    dry_run: bool,
    yes: bool,
    json: bool,
    require_sdk: bool,
) -> i32 {
    let mut req = InstallRequest {
        version: version.to_string(),
        os: current_os(),
        arch: current_arch(),
        dest_root: dest.unwrap_or_else(default_install_root),
        dry_run,
        yes,
    };

    let plan = match plan_install(&req) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("No se pudo resolver el plan de instalación: {}", e);
            eprintln!("Sugerencia: {}", cls_toolchain::DEFAULT_ASSET_HINT);
            return 1;
        }
    };

    if json {
        // En modo JSON nunca se imprime texto humano en stdout: un solo
        // documento válido (plan si dry-run, instalación si se instala).
        if dry_run {
            println!(
                "{}",
                serde_json::to_string_pretty(&plan).unwrap_or_default()
            );
            return 0;
        }
        if !yes {
            eprintln!("Error: --json --install requiere --yes (no hay prompt interactivo en JSON)");
            return 2;
        }
    } else {
        println!("Plan de instalación de LLVM {}", plan.version);
        println!("  asset:  {}", plan.asset);
        println!("  url:    {}", plan.url);
        println!("  destino: {}", plan.dest.display());
        println!("  formato: {}", plan.kind.label());
        if let Some(size) = plan.size {
            println!("  tamaño:  {:.1} MiB", size as f64 / (1024.0 * 1024.0));
        }
        for note in &plan.notes {
            println!("  nota:   {}", note);
        }
    }

    if dry_run {
        return 0;
    }

    if !yes {
        print!("¿Descargar e instalar en '{}'? [y/N] ", plan.dest.display());
        let _ = io::stdout().flush();
        let mut line = String::new();
        if io::stdin().read_line(&mut line).is_err() {
            return 1;
        }
        if !matches!(
            line.trim().to_ascii_lowercase().as_str(),
            "y" | "yes" | "s" | "si" | "sí"
        ) {
            println!("Cancelado.");
            return 1;
        }
        req.yes = true;
    }

    match install(&req) {
        Ok(inst) => {
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&inst).unwrap_or_default()
                );
            } else {
                println!();
                print_report(Some(&inst), version);
            }
            exit_for(&Some(inst), require_sdk)
        }
        Err(e) => {
            eprintln!("Falló la instalación de LLVM: {}", e);
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aot_status_json_has_stable_shape() {
        let status = cls_backend_aot_stack::AotStatus::default();
        let json = aot_status_json(&status);
        assert_eq!(json["backend"], "aot-stack");
        assert_eq!(json["stage"], "F1");
        assert!(json.get("toolchain_ready").is_some());
        assert!(json.get("missing").is_some());
    }
}

fn exit_for(inst: &Option<LlvmInstallation>, require_sdk: bool) -> i32 {
    match inst {
        None => 1,
        Some(i) if require_sdk && !sdk_ready(i) => 1,
        Some(_) => 0,
    }
}

fn print_report(inst: Option<&LlvmInstallation>, requested_version: &str) {
    println!("CLS setup — LLVM");
    println!("  versión solicitada: {}", requested_version);

    let Some(inst) = inst else {
        println!("  estado: NO ENCONTRADO");
        println!();
        println!("Sugerencias:");
        println!("  - clx setup llvm --install");
        println!("  - o instalá LLVM y apuntá LLVM_SYS_231_PREFIX al prefijo del SDK");
        return;
    };

    println!("  estado: encontrado ({})", inst.source);
    println!("  prefijo: {}", inst.prefix.display());
    println!("  bin:     {}", inst.bin_dir.display());
    if let Some(v) = &inst.version {
        println!("  versión: {}", v);
    }
    if let Some(t) = &inst.host_target {
        println!("  host:    {}", t);
    }
    if !inst.targets_built.is_empty() {
        println!("  targets: {}", inst.targets_built.join(", "));
    }
    println!(
        "  llvm-config: {}",
        inst.llvm_config
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "no encontrado".to_string())
    );
    println!(
        "  clang:       {}",
        inst.clang
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "no encontrado".to_string())
    );
    println!(
        "  lld-link:    {}",
        inst.lld_link
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "no encontrado".to_string())
    );
    println!("  headers C++: {}", yes_no(inst.has_llvm_ir_headers));
    println!("  headers C:   {}", yes_no(inst.has_llvm_c_headers));
    println!("  libs LLVM:   {}", yes_no(inst.has_static_libs));
    println!(
        "  LLVM-C:      dll={} lib={}",
        yes_no(inst.has_llvm_c_dll),
        yes_no(inst.has_llvm_c_lib)
    );
    println!();
    println!("  toolchain listo: {}", yes_no(toolchain_ready(inst)));
    println!("  SDK listo:       {}", yes_no(sdk_ready(inst)));
    println!("  inkwell listo:   {}", yes_no(inkwell_ready(inst)));

    let missing = missing_components(inst);
    if !missing.is_empty() {
        println!();
        println!("  Falta para inkwell:");
        for m in missing {
            println!("    - {}", m);
        }
        println!();
        println!("  Nota: el instalador oficial de Windows suele traer sólo el");
        println!("  toolchain (clang/lld), no el SDK de desarrollo. Usá");
        println!("  `clx setup llvm --install` o compilá LLVM desde fuente.");
    }
}

fn yes_no(v: bool) -> &'static str {
    if v {
        "sí"
    } else {
        "no"
    }
}
