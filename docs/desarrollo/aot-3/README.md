# AOT-3 — Backend nativo LLVM para CLS

> Rama: `AOT-3` (creada desde `master` en `d5860c6`).
> Estado: **F0/F1/F2 completos**; F2 emite objetos nativos del subset escalar
> (todavía no se ejecutan). wasmtime sigue siendo el backend estable/default.
> Objetivo: agregar un backend AOT nativo con LLVM/inkwell sin eliminar wasmtime.

## Resumen ejecutivo

CLS ya tiene dos caminos de ejecución que comparten frontend y typeck:

```
.clsx -> Lexer -> Parser -> TypeChecker -> AST aplanado -> WasmBackend -> WASM -> wasmtime/wasmi
```

AOT-3 agrega un tercer camino, **aditivo**:

```
.clsx -> Lexer -> Parser -> TypeChecker -> AST aplanado -> CIR tipado -> LLVM/inkwell -> objeto -> enlace -> binario nativo
```

La regla central es una API común:

- `trait BackendCompile` en `cls-backend-api`.
- `WasmPortableCompile` en `cls-backend-wasm-portable` (default portable; sigue usando wasmtime/wasmi).
- `lower_module` + verificador CIR en `cls-cir` (AST tipado → CIR, sin LLVM).
- `AotStackCompile` en `cls-backend-aot-stack` (CIR → LLVM/inkwell; desktop primero).
- El nodo de escritorio (`nodos/clx`) puede usar ambos.
- Un futuro nodo wasm/browser sólo puede depender del portable; **nunca** de inkwell/LLVM.
- wasmtime **no se elimina**. El JIT sigue siendo el default y el oráculo de paridad.

## Decisiones de arquitectura

| # | Decisión | Razón |
|---|---|---|
| D1 | Migración aditiva, no reescritura | El emisor WASM es la especificación de facto y el único oráculo de paridad. |
| D2 | `BackendCompile` object-safe, `&self`, `Send + Sync` | Los nodos eligen backend en runtime (`--backend wasm\|aot`) sin `Mutex`. |
| D3 | Crates separados por backend | Evita que el nodo wasm/browser arrastre LLVM; permite versionar el contrato. |
| D4 | CIR tipado y estructurado para AOT | Evita duplicar decisiones semánticas (coerciones, layouts, tags, llamadas) en el backend LLVM. |
| D5 | WASM sigue emitiendo desde el AST en v1 | No se toca el JIT; migrarlo a CIR es opcional y posterior. |
| D6 | Memoria: arena baja de 2 GiB con punteros absolutos | Conserva strings `(ptr<<32)\|len`, layouts y FFI zero-copy sin reescribir `cls-internals`. |
| D7 | Fallback `Arena32Offset` | Si el SO no permite reservar bajo 2 GiB, se usa offset + base con traducción. |
| D8 | Excepciones desktop v1: `setjmp/longjmp` en `cls-rt` | Reproduce `try/catch/finally` y el payload `(msg, span)` sin unwinder; MCU usa modo trap. |
| D9 | FFI reutiliza `libloading` + `libffi` | Ya funciona y soporta 16 args/ABI real; AOT agrega llamadas indirectas tipadas para símbolos conocidos. |
| D10 | LLVM 23.1.6 + inkwell 0.11.0 + `llvm23-1` | Versiones verificadas con `cargo search` (2026-11). |
| D11 | Debug: DWARF 5 en ELF/Mach-O; CodeView/PDB en Windows | Herramientas estándar (gdb/lldb/VS/WinDbg) y `llvm-dwarfdump --verify`. |
| D12 | AOT es desktop/trusted; browser/untrusted sigue en WASM | AOT elimina el sandbox de wasmtime; el modelo de seguridad debe ser explícito. |

## Fases

| Fase | Entregable | Duración relativa | Gate |
|---|---|---|---|
| F0 | Baseline, ADR, spike LLVM, CI mínimo | 1–2 semanas | `return 42` + `print` nativo en Win/Linux/macOS |
| F1 | API `BackendCompile`, crates, feature flags, extracción de pipeline/host | 2–3 semanas | `cargo test` verde; portable sin LLVM |
| F2 | CIR + verificación + emisión de objetos (subset escalar) | 3 semanas | 30 programas emiten `.o` válido y determinista |
| F3 | Runtime nativo + link + ejecución escalar | 4 semanas | 30 programas corren nativos; arranque ≤20 ms |
| F4a | Arena, strings, arrays, records, tuples, internals nativos | 4–6 semanas | 70–80% de `units/`; 21 tests de internals |
| F4b | FFI estructurado + CMX | 2–3 semanas | Suites FFI/CMX 100% |
| F4c | Clases, enums, magics, closures, excepciones | 3–4 semanas | Corpus restante 100% |
| F5 | Paridad total, sandbox, performance, hardening | 2–3 semanas | 92/92 + 24/25 + diferenciales; 0 P0/P1 |
| F6 | Release, firma, rollback | 1–2 semanas | Artefactos firmados; portable intacto |

Estimación: **~13–18 semanas** para un AOT útil (escalares + datos + FFI/CMX, sin paridad total); **~22–28 semanas** para paridad completa. Son órdenes de magnitud, no compromisos.

## Documentos

- [`MIGRATION_PLAN.md`](MIGRATION_PLAN.md) — arquitectura, crates, fases y criterios de aceptación.
- [`BACKEND_API.md`](BACKEND_API.md) — trait `BackendCompile`, request/artifact, wiring de nodos y feature flags.
- [`FEATURE_MATRIX.md`](FEATURE_MATRIX.md) — inventario de features del lenguaje y dificultad AOT.
- [`RUNTIME_LLVM.md`](RUNTIME_LLVM.md) — memoria, runtime, excepciones, FFI, LLVM/inkwell, debug y MCU.
- [`TESTING_CI.md`](TESTING_CI.md) — baseline, bug de CRLF, matriz de tests, CI, benchmarks y rollback.

## Estado de implementación (F0/F1/F2)

- `clx setup llvm` detecta LLVM en Windows/Linux/macOS y distingue **toolchain**
  (`clang`, `lld-link`) de **SDK** (`llvm-config`, headers, libs).
- `clx setup llvm --install` descarga el SDK oficial a
  `~/.cls/toolchains/llvm-<version>/`; `--dry-run` muestra el plan.
- `clx setup aot` reporta el estado del backend nativo/inkwell.
- `cls-backend-api` compila el trait `BackendCompile` y sus tipos.
- `cls-backend-wasm-portable` implementa `WasmPortableCompile` y compila un
  `main` mínimo a WASM.
- `cls-cir` implementa el CIR tipado (funciones, locales, bloques,
  instrucciones de tres direcciones y terminadores), el lowering escalar desde
  el AST y un verificador de CFG/dominancia/tipos.
- `cls-backend-aot-stack` implementa `AotStackCompile`, valida toolchain/SDK y
  tiene dos spikes: `clang` (IR → objeto COFF/ELF/Mach-O) e **inkwell** (crea,
  verifica e imprime IR con LLVM 23.1.6).
- **F2**: `AotStackCompile::compile` baja AST → CIR → LLVM IR → objeto con
  inkwell. Salidas `Object`, `LlvmIr`, `Bitcode` y `Assembly`; `Executable`
  queda para F3.
- `examples/test/aot-parity` confirma el baseline JIT: **116 PASS / 0 FAIL /
  1 SKIP** (92/92 units + 24/1 availible).

### F2: subset escalar

Soportado: `Int`/`i64`, `Float`/`f64`, `Bool`, `Char`; `var`/`const` locales;
funciones con params/retorno escalares; `if`/`elif`/`else`, `while`, `loop`,
`for`, `switch`, `with`, `when`; `return`/`break`/`continue`; `+ - * / % **`,
comparaciones, `&&`/`||` short-circuit, bit a bit y shifts; asignaciones
simples/compuestas; `++`/`--`; ternario legacy, `?:` e `if`-expresión con
`* <-`; llamadas directas, recursión y `print`. `main` usa la firma
`(args: String[]) -> int` con `args` opaco (strings = F4a).

Fuera de F2, con error y span accionable: strings, arrays, records, tuplas,
clases, enums, `match`, closures, FFI, excepciones, `for each`, CMX y globals
mutables.

La salida se valida con `llvm-readobj --file-headers`, es determinista
(compilando dos veces el mismo fuente) y respeta el triple nativo. Los tests
`f2_scalar` cubren 38 programas, introspección de objeto/IR/bitcode/assembly y
el error explícito de `Executable`.

Para probar manualmente:

```powershell
cargo run -p cls-backend-aot-stack --features inkwell --example emit_object -- \
  programa.clsx --emit obj -o programa.obj
```

Los símbolos runtime que el objeto referencia (y que implementará F3) son:
`cls_rt_print_i64`, `cls_rt_print_f64`, `cls_rt_print_bool`,
`cls_rt_print_char`, `cls_rt_print_end`, `cls_rt_panic_div_zero`,
`cls_rt_pow_i64` y `cls_rt_pow_f64`.

La instalación oficial de LLVM en Windows no incluye el SDK de desarrollo; por
eso `clx setup llvm` marca `SDK listo: no` hasta instalar el archivo
`clang+llvm-...-windows-msvc.tar.xz` o compilar LLVM desde fuente. En esta
máquina `clx setup llvm --install` instaló el SDK 23.1.6 completo y el probe
ahora lo prefiere sobre `C:\Program Files\LLVM`.

### inkwell en Windows

El SDK oficial 23.1.6 tiene dos defectos: `llvm-config --system-libs` emite
rutas de la máquina de build (`S:/llvm/.../zstd_static.lib`) y sus libs
estáticas usan `rpmalloc`, que choca con el CRT de Rust. La solución es enlazar
dinámicamente `LLVM-C.dll`:

- `llvm-sys` con `no-llvm-linking` + `disable-alltargets-init`;
- wrappers de `LLVMInitializeAll*` compilados localmente con `cc`;
- `build.rs` detecta el SDK y enlaza `LLVM-C.lib`/`libLLVM-C`;
- en runtime, `LLVM-C.dll` debe estar en `PATH` o junto al binario.

## Metodología

El plan se construyó con seis workstreams de análisis en paralelo, cada uno con acceso de sólo lectura al repositorio:

1. **Arquitectura y crates** — mapa de dependencias, acoplamientos y diseño de `BackendCompile`/crates.
2. **Features del lenguaje** — inventario AST/typeck/backend y matriz de dificultad AOT.
3. **Backend WASM e IR** — qué se reutiliza, qué es WASM-específico y diseño del CIR.
4. **Runtime y FFI** — host functions, memoria, internals, excepciones, libffi/libloading.
5. **LLVM/inkwell** — versiones 2026, build Windows/Linux/macOS, objetos, DWARF/CodeView, MCU.
6. **Testing/CI** — baseline real, bug de CRLF, matriz de paridad, workflows, benchmarks y rollback.

Los informes completos se resumieron en estos documentos; las decisiones controvertidas (memoria, excepciones, ABI) se resolvieron explícitamente en la tabla de decisiones y en `RUNTIME_LLVM.md`.

## Hallazgos que cambian el orden de trabajo

1. **El baseline JIT está mal medido por CRLF.** El reporte de `30 PASS / 62 FAIL` en `units/` es un artefacto de comparar `.expect` con CRLF contra salida LF. Normalizando, el agente de CI midió **92 PASS / 0 FAIL**; en `availible/`, **24 PASS + 1 SKIP**. Es P0 corregir el runner antes de usar la suite como gate de AOT.
2. **No existe un nodo wasm/browser en el workspace.** Hay `clx`, `clxb`, `clxr`; la regla “el nodo wasm sólo lleva el portable” se materializa en las aristas de crates y en un futuro `nodos/clxw`, no en un crate existente.
3. **`clx build` hoy no compila:** empaqueta fuente en `.clsapp` (`nodos/clx/src/subcommands/build.rs`). AOT-3 es la primera vez que `build` produce un artefacto ejecutable nativo.
4. **LLVM no está instalado.** En Windows el paquete oficial no trae `llvm-config` ni librerías estáticas para `llvm-sys`; hay que compilar LLVM desde fuente o usar un build verificado. Es el mayor riesgo de toolchain.
5. **El FFI actual es lento por llamada** (`Cif::new` por invocación, wrapper `Val` dinámico, varias `Vec`). AOT puede mejorar esto, pero la optimización del bridge también aplica al JIT y es un quick win independiente.

## Preguntas abiertas

1. ¿“Nodo wasm” significa un futuro `clxw` browser, o `clx` compilado a wasm32? Hoy no existe; el plan asume lo primero.
2. ¿Microcontroladores son requisito de v1 o fase posterior? ¿`thumbv7em`, `riscv32`, ambos? AVR queda fuera de v1 (punteros de 16 bits incompatibles con el ABI packed).
3. ¿El objetivo primario es performance nativa, binario standalone, o ambos? Cambia la prioridad de F3/F4.
4. ¿Se acepta reservar 2 GiB de VA y no tener GC móvil en v1? Es la condición para reutilizar layouts/internals/FFI.
5. ¿`clx build --aot` linkea LLVM dentro de `clx`, o invoca un binario separado `cls-aot`? La segunda opción mantiene `clx` liviano.
6. ¿Compilar LLVM en Windows es aceptable, o preferís CI en Linux/WSL y binarios Windows cross-compilados?
