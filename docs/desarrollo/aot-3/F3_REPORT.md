# Reporte F3 — Runtime nativo, link y ejecución escalar

- **Rama:** `AOT-3`
- **Commit principal:** `a8122d1`
- **Fecha:** 2026-12-06
- **Estado:** F3 completado. Windows/MSVC validado; ramas Linux/macOS
  implementadas, pendientes de CI.

## Resultado

El backend AOT ya ejecuta el **subset escalar** como binario nativo real:

```text
.clsx -> frontend/typeck -> flatten -> CIR -> LLVM -> objeto
      -> link con cls-aot-runtime -> .exe/.bin -> ejecución
```

`clx` incorpora `--backend wasm|aot` en `run` y `build`. El default sigue
siendo wasm/JIT y el build portable no enlaza LLVM.

## Entregado

### 1. `cls-aot-runtime`

Nuevo crate staticlib + rlib con la ABI que consumen los objetos de F2:

- `cls_rt_print_{i64,f64,bool,char}` y `cls_rt_print_end` con la semántica del
  host WASM (espacio entre argumentos, newline al final).
- `cls_rt_pow_{i64,f64}` con `libm::pow` (paridad con `cls-internals`).
- `cls_rt_panic_div_zero` y `cls_rt_panic_div_overflow`: stderr con span y
  `exit(1)`.
- `cls_rt_exit`, `cls_rt_run` y el `main` C del ejecutable, que llama
  `cls_entry(i64) -> i64` (el `main` CLS renombrado para no chocar con la CRT).
- F3 usa el handle opaco `0` para `args`; `String[]` llega en F4a sin cambiar la
  firma.

### 2. Link driver

`cls-backend-aot-stack/src/link.rs`:

- descubre `clang` (toolchain LLVM, `AotOptions::linker` o `PATH`);
- descubre el runtime en `AotOptions::runtime_lib`, `CLS_AOT_RUNTIME_LIB`, junto
  al ejecutable y en `target/{debug,release}`;
- Windows/MSVC agrega las libs de la staticlib de Rust (`ws2_32`,
  `synchronization`, `ntdll`, `userenv`, `advapi32`, `bcrypt`, `dbghelp`);
- Linux usa `-no-pie` + `pthread/dl/m/rt/util/gcc_s`; macOS clang + frameworks;
- `OutputKind::Executable` devuelve los bytes en `NativeArtifact::executable`.

### 3. P2 resuelto

- `INT64_MIN / -1` -> chequeo explícito y `cls_rt_panic_div_overflow` (LLVM
  `sdiv` es UB).
- `INT64_MIN % -1` -> `0` sin ejecutar `srem` (WASM devuelve 0).

### 4. CLI

```powershell
cargo build -p cls-aot-runtime
cargo build -p clx --features aot

clx run --backend aot programa.clsx
clx build --backend aot programa.clsx -o dist/app
```

## Evidencia

| Suite | Resultado |
|---|---|
| `cargo test -p cls-aot-runtime` | **3 PASS** |
| `cargo test -p cls-cir` | **21 PASS** |
| `cargo test -p cls-backend-aot-stack` (sin feature) | **15 PASS** |
| `cargo test -p cls-backend-aot-stack --features inkwell` | **23 PASS + 1 ignored** |
| `cargo test -p clx --features aot` | **15 PASS** |
| Oráculo JIT de los 44 programas F3 | **44 PASS / 0 FAIL** |
| Paridad wasm (`run-parity.ps1 -Backend wasm`) | **116 PASS / 0 FAIL / 1 SKIP** |
| `cargo tree -p clx` (default) | sin `inkwell`/`llvm-sys` |
| Ejecutable AOT | 271.872 bytes; sin LLVM/wasmtime/cranelift |

Demo real:

```text
$ clx run --backend aot demo.clsx
1024 120 2.5 true
exit=42

$ clx build --backend aot demo.clsx -o built
ejecutable AOT: ...\built.exe (271872 bytes)
$ built.exe
1024 120 2.5 true
exit=42
```

`llvm-readobj --coff-imports` sobre el ejecutable AOT no muestra `LLVM-C.dll`,
`wasmtime` ni `wasmer`. La suite `f3_execute` compila y ejecuta 44 programas
(37 de F2 + 7 de formato, pow, división signed y resto overflow) y compara
stdout/exit contra el JIT.

### Benchmark de arranque

Gate del plan: p50 ≤ 20 ms.

- p50 aislado observado: **30,8 ms** (rango 31-75 ms según carga del host).
- Ejecutable C trivial con el mismo `Command`: **38,7-70 ms** en la misma
  corrida.
- Conclusión: la creación de procesos de Windows/Defender domina; el runtime
  AOT no agrega un costo medible. El gate de 20 ms no se alcanza en este host
  por el piso de creación de procesos, no por el código generado.
- El benchmark está `#[ignore]` para no medirlo bajo la contención de los 44
  links:

```powershell
cargo test -p cls-backend-aot-stack --features inkwell --test f3_execute -- `
  --ignored --exact startup_p50_is_competitive --nocapture
```

## Limitaciones

- Validación de ejecución completa en Windows/MSVC con LLVM 23.1.6. Linux y
  macOS tienen el link driver implementado pero no se ejecutaron en esta
  máquina; quedan para CI.
- `String[]`/args reales, memoria, arrays, records, FFI, CMX, clases, enums,
  closures y excepciones siguen en F4a/F4b/F4c.
- Para distribuir, el runtime (`cls_aot_runtime.lib`/`libcls_aot_runtime.a`)
  debe viajar junto a `clx` o definirse `CLS_AOT_RUNTIME_LIB`.
- AOT es desktop/trusted: no tiene el sandbox de wasmtime.

## Próximo

**F4a:** `Arena32Absolute`, strings, arrays, records, tuples,
`cls-internals` nativo y materialización de `String[]` en el entrypoint.
