//! Runtime nativo del backend AOT de CLS (F3).
//!
//! Expone la ABI C `cls_rt_*` que consumen los objetos generados por
//! `cls-backend-aot-stack` y el entrypoint del proceso (`main`), que llama a
//! `cls_entry(args_handle) -> i64` (símbolo del `main` CLS compilado).
//!
//! Alcance F3: subset escalar. La representación de `String[]` (argumentos)
//! todavía no existe, así que el handle de `args` es `0`; F4a lo reemplaza por
//! un array real sin cambiar la firma `entry(i64) -> i64`.
//!
//! Semántica de `print`: idéntica al host WASM:
//!
//! - un espacio entre argumentos de una misma llamada (nunca al inicio);
//! - `print_end` escribe un newline y resetea el estado.
//!
//! `cls_rt_panic_div_zero` y `cls_rt_panic_div_overflow` reportan a stderr con
//! el span CLS (`(line << 32) | col`) y terminan el proceso con código 1.
//! `INT64_MIN % -1` no es un trap: el lowering lo resuelve a `0` antes de
//! emitir `srem` (el `srem` de LLVM es UB en ese caso).

#![deny(unsafe_op_in_unsafe_fn)]

use std::fmt::Write as _;
use std::io::Write as _;
use std::sync::atomic::{AtomicBool, Ordering};

/// Handle opaco de `main(args: String[])` en F3 (sin strings todavía).
pub const NO_ARGS: i64 = 0;

static FIRST_IN_LINE: AtomicBool = AtomicBool::new(true);

/// Firma del `main` CLS compilado (`main(args: String[]) -> int`).
pub type ClsEntry = extern "C" fn(i64) -> i64;

// ── Salida ────────────────────────────────────────────────────────────────

fn write_stdout(bytes: &[u8]) {
    let stdout = std::io::stdout();
    let mut lock = stdout.lock();
    // Sin buffering propio: el orden con stderr debe ser el de ejecución.
    let _ = lock.write_all(bytes);
    let _ = lock.flush();
}

fn write_stderr(bytes: &[u8]) {
    let stderr = std::io::stderr();
    let mut lock = stderr.lock();
    let _ = lock.write_all(bytes);
    let _ = lock.flush();
}

fn print_arg(value: &str) {
    let first = FIRST_IN_LINE.load(Ordering::Relaxed);
    if first {
        write_stdout(value.as_bytes());
        FIRST_IN_LINE.store(false, Ordering::Relaxed);
    } else {
        let mut out = String::with_capacity(value.len() + 1);
        out.push(' ');
        out.push_str(value);
        write_stdout(out.as_bytes());
    }
}

pub fn format_f64(value: f64) -> String {
    format!("{value}")
}

pub fn format_i64(value: i64) -> String {
    value.to_string()
}

// ── ABI cls_rt_print_* ────────────────────────────────────────────────────

#[no_mangle]
pub extern "C" fn cls_rt_print_i64(value: i64) {
    print_arg(&format_i64(value));
}

#[no_mangle]
pub extern "C" fn cls_rt_print_f64(value: f64) {
    print_arg(&format_f64(value));
}

#[no_mangle]
pub extern "C" fn cls_rt_print_bool(value: i32) {
    print_arg(if value != 0 { "true" } else { "false" });
}

#[no_mangle]
pub extern "C" fn cls_rt_print_char(value: i32) {
    // Igual que el host WASM: byte 0..255, UTF-8 lossy para >= 128.
    let byte = (value as i64 & 0xff) as u8;
    let bytes = [byte];
    let text = String::from_utf8_lossy(&bytes);
    print_arg(&text);
}

#[no_mangle]
pub extern "C" fn cls_rt_print_end() {
    write_stdout(b"\n");
    FIRST_IN_LINE.store(true, Ordering::Relaxed);
}

// ── Operaciones runtime ───────────────────────────────────────────────────

/// `**` entero: paridad exacta con `cls-internals` (`libm::pow` + cast
/// saturante de Rust, y `1` para exponente 0).
#[no_mangle]
pub extern "C" fn cls_rt_pow_i64(base: i64, exponent: i64) -> i64 {
    if exponent == 0 {
        1
    } else {
        libm::pow(base as f64, exponent as f64) as i64
    }
}

#[no_mangle]
pub extern "C" fn cls_rt_pow_f64(base: f64, exponent: f64) -> f64 {
    libm::pow(base, exponent)
}

#[no_mangle]
pub extern "C" fn cls_rt_exit(code: i64) -> ! {
    std::process::exit(code as i32)
}

// ── Traps ─────────────────────────────────────────────────────────────────

fn fail_runtime(message: &str, span: i64) -> ! {
    let line = (span as u64 >> 32) as u32;
    let col = (span as u64 & 0xffff_ffff) as u32;
    let mut report = String::new();
    let _ = write!(report, "[Runtime Error] {message}");
    if line > 0 {
        let _ = write!(report, " ({line}:{col})");
    }
    report.push('\n');
    write_stderr(report.as_bytes());
    std::process::exit(1)
}

#[no_mangle]
pub extern "C" fn cls_rt_panic_div_zero(span: i64) -> ! {
    fail_runtime("División por cero", span)
}

#[no_mangle]
pub extern "C" fn cls_rt_panic_div_overflow(span: i64) -> ! {
    fail_runtime("Desbordamiento en división entera (INT64_MIN / -1)", span)
}

// ── Entrypoint ────────────────────────────────────────────────────────────

/// Ejecuta el `main` CLS y devuelve su código de salida.
///
/// En F3 los argumentos del proceso no se materializan (strings = F4a): el
/// handle es [`NO_ARGS`]. La firma se mantiene para que F4a sólo cambie la
/// construcción del handle.
pub fn run_entry(entry: ClsEntry) -> i32 {
    entry(NO_ARGS) as i32
}

#[no_mangle]
pub extern "C" fn cls_rt_run(entry: ClsEntry) -> i32 {
    run_entry(entry)
}

#[cfg(not(test))]
mod process_entry {
    unsafe extern "C" {
        // `main` CLS compilado por cls-backend-aot-stack (renombrado para no
        // chocar con el `main` C del proceso).
        fn cls_entry(args: i64) -> i64;
    }

    /// Entrypoint C del ejecutable AOT. La CRT llama a este `main` con
    /// `argc/argv`; F3 ignora los argumentos (strings = F4a).
    #[no_mangle]
    pub extern "C" fn main(_argc: i32, _argv: *const *const u8) -> i32 {
        // SAFETY: `cls_entry` la define el objeto CLS enlazado en este mismo
        // ejecutable con la firma `i64 (i64)` (ABI de `main` del backend).
        let code = unsafe { cls_entry(super::NO_ARGS) };
        code as i32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_scalars_like_the_jit() {
        assert_eq!(format_i64(42), "42");
        assert_eq!(format_i64(-7), "-7");
        assert_eq!(format_f64(2.5), "2.5");
        assert_eq!(format_f64(1.0 / 3.0), "0.3333333333333333");
        assert_eq!(format_f64(1000000.0), "1000000");
    }

    #[test]
    fn pow_matches_internals_semantics() {
        assert_eq!(cls_rt_pow_i64(2, 10), 1024);
        assert_eq!(cls_rt_pow_i64(5, 0), 1);
        assert_eq!(cls_rt_pow_i64(-3, 3), -27);
        // libm::pow(2,-1) = 0.5 -> cast saturante a i64 = 0.
        assert_eq!(cls_rt_pow_i64(2, -1), 0);
        assert_eq!(cls_rt_pow_f64(2.0, 10.0), 1024.0);
    }

    #[test]
    fn entry_receives_the_opaque_args_handle() {
        extern "C" fn entry(args: i64) -> i64 {
            args + 42
        }
        assert_eq!(run_entry(entry), 42);
    }
}
