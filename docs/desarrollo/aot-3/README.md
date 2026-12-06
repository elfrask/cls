# AOT-3 — Backend nativo LLVM para CLS

> Rama: `AOT-3` (creada desde `master` en `d5860c6`).
> Estado: **F0/F1/F2/F3 completos**. El subset escalar ya se ejecuta como
> binario nativo (`clx run/build --backend aot`). wasmtime sigue siendo el
> backend estable/default y el oráculo de paridad.
> Objetivo: agregar un backend AOT nativo con LLVM/inkwell sin eliminar wasmtime.

## Resumen ejecutivo

CLS ya tiene dos caminos de ejecución que comparten frontend y typeck:

```text
.clsx -> Lexer -> Parser -> TypeChecker -> AST aplanado -> WasmBackend
      -> WASM -> wasmtime/wasmi
```

AOT-3 agrega un tercer camino, **aditivo**:

```text
.clsx -> Lexer -> Parser -> TypeChecker -> AST aplanado -> CIR tipado
      -> LLVM/inkwell -> objeto -> link con cls-aot-runtime -> binario nativo
```

La regla central es una API común:

- `trait BackendCompile` en `cls-backend-api`.
- `WasmPortableCompile` en `cls-backend-wasm-portable` (default portable; sigue
  usando wasmtime/wasmi).
- `lower_module` + verificador CIR en `cls-cir` (AST tipado -> CIR, sin LLVM).
- `AotStackCompile` en `cls-backend-aot-stack` (CIR -> LLVM/inkwell; desktop
  primero).
- `cls-aot-runtime` provee la ABI `cls_rt_*`, el entrypoint C y el runtime de
  soporte que se enlaza con el objeto.
- El nodo de escritorio (`nodos/clx`) usa ambos con `--backend wasm|aot`.
- Un futuro nodo wasm/browser sólo puede depender del portable; **nunca** de
  inkwell/LLVM.
- wasmtime **no se elimina**. El JIT sigue siendo el default.

## Decisiones de arquitectura

| # | Decisión | Razón |
|---|---|---|
| D1 | Migración aditiva, no reescritura | El emisor WASM es la especificación de facto y el único oráculo de paridad. |
| D2 | `BackendCompile` object-safe, `&self`, `Send + Sync` | Los nodos eligen backend en runtime sin `Mutex`. |
| D3 | Crates separados por backend | Evita que el nodo wasm/browser arrastre LLVM. |
| D4 | CIR tipado y estructurado para AOT | Evita duplicar decisiones semánticas en el backend LLVM. |
| D5 | WASM sigue emitiendo desde el AST en v1 | No se toca el JIT; migrarlo a CIR es opcional y posterior. |
| D6 | Memoria: arena baja de 2 GiB con punteros absolutos | Conserva strings `(ptr<<32)\|len`, layouts y FFI zero-copy (F4a). |
| D7 | Fallback `Arena32Offset` | Si el SO no permite reservar bajo 2 GiB (F4a). |
| D8 | Excepciones desktop v1: `setjmp/longjmp` | Reproduce `try/catch/finally` y el payload `(msg, span)` (F4c). |
| D9 | FFI reutiliza `libloading` + `libffi` | Ya funciona y soporta 16 args/ABI real (F4b). |
| D10 | LLVM 23.1.6 + inkwell 0.11.0 + `llvm23-1` | Versiones verificadas. |
| D11 | Debug: DWARF 5 y CodeView/PDB | Herramientas estándar (F4/F5). |
| D12 | AOT es desktop/trusted; browser/untrusted sigue en WASM | AOT elimina el sandbox de wasmtime. |

## Fases

| Fase | Entregable | Duración relativa | Gate |
|---|---|---|---|
| F0 | Baseline, ADR, spike LLVM, CI mínimo | 1-2 semanas | **Completado** |
| F1 | API `BackendCompile`, crates, feature flags | 2-3 semanas | **Completado**: portable sin LLVM |
| F2 | CIR + verificación + emisión de objetos (subset escalar) | 3 semanas | **Completado**: 37 programas emiten `.o` determinista |
| F3 | Runtime nativo + link + ejecución escalar | 4 semanas | **Completado**: 44 programas nativos, traps y arranque medidos |
| F4a | Arena, strings, arrays, records, tuples, internals nativos | 4-6 semanas | 70-80% de `units/`; 21 tests de internals |
| F4b | FFI estructurado + CMX | 2-3 semanas | Suites FFI/CMX 100% |
| F4c | Clases, enums, magics, closures, excepciones | 3-4 semanas | Corpus restante 100% |
| F5 | Paridad total, sandbox, performance, hardening | 2-3 semanas | 92/92 + 24/25 + diferenciales; 0 P0/P1 |
| F6 | Release, firma, rollback | 1-2 semanas | Artefactos firmados; portable intacto |

Estimación: **~13-18 semanas** para un AOT útil (escalares + datos + FFI/CMX,
sin paridad total); **~22-28 semanas** para paridad completa.

## Estado de implementación

### F0/F1: toolchain y API

- `clx setup llvm` detecta LLVM en Windows/Linux/macOS y distingue **toolchain**
  (`clang`, `lld-link`) de **SDK** (`llvm-config`, headers, libs).
- `clx setup llvm --install` descarga el SDK oficial a
  `~/.cls/toolchains/llvm-<version>/`; `--dry-run` muestra el plan.
- `clx setup aot` reporta el estado del backend nativo/inkwell.
- `cls-backend-api` define `BackendCompile` y sus tipos.
- `cls-backend-wasm-portable` implementa `WasmPortableCompile`.
- `cls-backend-aot-stack` enlaza LLVM-C dinámicamente en Windows
  (`no-llvm-linking` + wrappers propios) y detecta el SDK gestionado.

### F2: CIR y objetos

- `cls-cir` implementa el CIR tipado (funciones, locales, bloques,
  instrucciones de tres direcciones y terminadores), el lowering escalar desde
  el AST y un verificador de CFG/dominancia/tipos/firmas.
- `AotStackCompile::compile` baja `AST -> CIR -> LLVM IR -> objeto` con inkwell.
- Salidas `Object`, `LlvmIr`, `Bitcode` y `Assembly`; `Executable` se agregó en
  F3.
- El lowering rechaza con span todo lo que queda en F4: strings, arrays,
  records, tuplas, clases, enums, `match`, closures, FFI, excepciones,
  `for each`, CMX y globals mutables.
- Los shifts enteros enmascaran el contador a 6 bits para replicar WASM.
- `INT64_MIN / -1` y `INT64_MIN % -1` quedaron resueltos en F3.

La suite `f2_scalar` valida 37 programas: objeto con magic COFF/ELF/Mach-O,
triple del host, `main` con firma `i64 (i64)`, determinismo byte a byte,
`llvm-readobj --file-headers` y salidas IR/bitcode/assembly.

### F3: runtime, link y ejecución

Nuevo crate **`cls-aot-runtime`** (staticlib + rlib):

| Símbolo | Firma | Semántica |
|---|---|---|
| `cls_rt_print_i64` | `(i64) -> void` | Imprime el entero |
| `cls_rt_print_f64` | `(f64) -> void` | `Display` de Rust (igual que el JIT) |
| `cls_rt_print_bool` | `(i32) -> void` | `true`/`false` |
| `cls_rt_print_char` | `(i32) -> void` | Byte 0..255, UTF-8 lossy |
| `cls_rt_print_end` | `() -> void` | Newline y reset de `first_in_line` |
| `cls_rt_pow_i64` | `(i64, i64) -> i64` | `libm::pow` + cast (paridad con internals) |
| `cls_rt_pow_f64` | `(f64, f64) -> f64` | `libm::pow` |
| `cls_rt_panic_div_zero` | `(i64) -> !` | Reporte con span y `exit(1)` |
| `cls_rt_panic_div_overflow` | `(i64) -> !` | `INT64_MIN / -1` (LLVM `sdiv` es UB) |
| `cls_rt_exit` | `(i64) -> !` | Termina el proceso |
| `cls_rt_run` | `(fn(i64)->i64) -> i32` | Ejecuta el entry con args opacos |

`print` replica el host WASM: un espacio entre argumentos de la misma llamada,
sin espacio inicial, newline al final.

Entrypoint: el codegen renombra el `main` CLS a `cls_entry` cuando emite un
ejecutable (el símbolo `main` lo define la CRT). El runtime define el `main` C,
llama `cls_entry(0)` y devuelve el código de salida. En F3 los argumentos del
proceso no se materializan (`String[]` = F4a); la firma ya es la definitiva.

Link driver (`cls-backend-aot-stack/src/link.rs`):

- `clang` del SDK LLVM, `AotOptions::linker` o `PATH`;
- runtime en `AotOptions::runtime_lib`, `CLS_AOT_RUNTIME_LIB`, junto al
  ejecutable o en `target/{debug,release}`;
- Windows/MSVC: `clang` descubre MSVC/Windows SDK y se agregan las libs que
  necesita la staticlib de Rust (`ws2_32`, `synchronization`, `ntdll`, etc.);
- Linux: `-no-pie` + `pthread/dl/m/rt/util/gcc_s`;
- macOS: `clang` + frameworks mínimos.

P2 resuelto:

- `INT64_MIN / -1` -> `cls_rt_panic_div_overflow` (trap, exit 1);
- `INT64_MIN % -1` -> `0` sin ejecutar `srem` (UB en LLVM).

`clx` incorpora `--backend wasm|aot` en `run` y `build`. El feature `aot` de
`clx` propaga `inkwell` a `cls-backend-aot-stack`; sin él, el comando devuelve
un error accionable y el binario portable no enlaza LLVM.

```powershell
cargo build -p cls-aot-runtime
cargo build -p clx --features aot
clx run --backend aot programa.clsx
clx build --backend aot programa.clsx -o dist/app
```

La suite `f3_execute` compila y corre 44 programas (37 de F2 + 7 de formato,
pow, división signed y overflow de resto), valida stdout/exit code, los traps,
el símbolo `cls_entry`, la ausencia de wasmtime/cranelift en el binario y mide
el arranque p50/p95.

### Paridad

`examples/test/aot-parity` confirma el baseline JIT: **116 PASS / 0 FAIL /
1 SKIP** (92/92 units + 24/1 availible). El camino wasmtime/JIT no se modificó
en F3.

## Documentos

- [`MIGRATION_PLAN.md`](MIGRATION_PLAN.md) — arquitectura, crates, fases y criterios.
- [`BACKEND_API.md`](BACKEND_API.md) — trait `BackendCompile`, request/artifact y wiring.
- [`FEATURE_MATRIX.md`](FEATURE_MATRIX.md) — inventario de features y dificultad AOT.
- [`RUNTIME_LLVM.md`](RUNTIME_LLVM.md) — memoria, runtime, excepciones, FFI, LLVM, debug y MCU.
- [`TESTING_CI.md`](TESTING_CI.md) — baseline, matriz de tests, CI, benchmarks y rollback.
- [`AGENT_LOG.md`](AGENT_LOG.md) — bitácora de sesiones y evidencia.
- [`F3_REPORT.md`](F3_REPORT.md) — reporte de la fase F3.

## Próximos pasos

1. **F4a**: `Arena32Absolute`, strings, arrays, records, tuples y
   `cls-internals` nativo; materializar `String[]` en el entrypoint.
2. Extraer `cls-compile-driver` y `cls-runtime-host` para compartir pipeline y
   host functions entre JIT/AOT.
3. Extender la paridad AOT a los programas con strings/arrays y agregar el
   benchmark diferencial contra wasmtime.
4. F4b: FFI (`libloading`/`libffi`) y CMX.
5. F4c: clases, enums, closures y excepciones.
6. Mantener wasmtime como default y ejecutar paridad en cada fase.
