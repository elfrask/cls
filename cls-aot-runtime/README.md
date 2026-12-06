# cls-aot-runtime

Runtime nativo del backend AOT de CLS. Expone la ABI C `cls_rt_*` que consumen
los objetos emitidos por `cls-backend-aot-stack` y el entrypoint del ejecutable.

```text
objeto CLS (cls_entry) ──► cls-aot-runtime (staticlib) ──► ejecutable nativo
```

## Uso

```powershell
cargo build -p cls-aot-runtime
```

Genera `target/debug/cls_aot_runtime.lib` (Windows/MSVC) o
`target/debug/libcls_aot_runtime.a` (Linux/macOS). El link driver de
`cls-backend-aot-stack` lo busca en:

1. `AotOptions::runtime_lib` (API);
2. `CLS_AOT_RUNTIME_LIB` (env);
3. junto al ejecutable y en `target/{debug,release}`.

## ABI F3

| Símbolo | Firma | Semántica |
|---|---|---|
| `cls_rt_print_i64` | `(i64) -> void` | Imprime el entero |
| `cls_rt_print_f64` | `(f64) -> void` | Imprime con `Display` de Rust (igual que el JIT) |
| `cls_rt_print_bool` | `(i32) -> void` | `true`/`false` |
| `cls_rt_print_char` | `(i32) -> void` | Byte 0..255, UTF-8 lossy |
| `cls_rt_print_end` | `() -> void` | Newline y reset de `first_in_line` |
| `cls_rt_pow_i64` | `(i64, i64) -> i64` | `libm::pow` + cast, igual que `cls-internals` |
| `cls_rt_pow_f64` | `(f64, f64) -> f64` | `libm::pow` |
| `cls_rt_panic_div_zero` | `(i64) -> !` | Reporte con span y `exit(1)` |
| `cls_rt_panic_div_overflow` | `(i64) -> !` | `INT64_MIN / -1` (LLVM `sdiv` es UB) |
| `cls_rt_exit` | `(i64) -> !` | Termina el proceso |
| `cls_rt_run` | `(entry: fn(i64)->i64) -> i32` | Ejecuta el entry con args opacos |

`print` replica el host WASM: **un espacio entre argumentos** de la misma
llamada y newline al final; el primer argumento no lleva espacio inicial.

## Entrypoint

El codegen renombra el `main` CLS a `cls_entry` cuando emite un ejecutable (el
símbolo `main` lo define la CRT). El runtime define:

```rust
#[no_mangle]
pub extern "C" fn main(argc: i32, argv: *const *const u8) -> i32
```

que llama `cls_entry(0)` y devuelve su resultado. En F3 los argumentos del
proceso no se materializan (`String[]` llega en F4a); la firma de `cls_entry`
ya es la definitiva.

## Traps

`cls_rt_panic_div_zero` y `cls_rt_panic_div_overflow` escriben a stderr:

```text
[Runtime Error] División por cero (line:col)
[Runtime Error] Desbordamiento en división entera (INT64_MIN / -1) (line:col)
```

y salen con código 1. `INT64_MIN % -1` no es trap: el lowering entrega `0` sin
ejecutar `srem` (UB en LLVM).
