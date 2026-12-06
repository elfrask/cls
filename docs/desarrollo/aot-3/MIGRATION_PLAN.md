# Plan de migración AOT-3

## 1. Objetivo y no-objetivos

### Objetivo

Agregar un backend AOT nativo a CLS que:

- compile CLS a un objeto nativo con LLVM/inkwell;
- use un IR tipado y depurable (CIR) con spans, tipos y locations;
- comparta frontend, typeck, resolución de imports, flatten, runtime de host y FFI con el JIT;
- exponga la misma interfaz que el backend portable mediante `trait BackendCompile`;
- funcione en desktop primero (Windows/Linux/macOS x86_64/aarch64);
- pueda crecer a microcontroladores (`thumbv7em`, `riscv32`) sin rehacer el frontend.

### No-objetivos de AOT-3 (v1)

- **No** eliminar wasmtime ni wasmi.
- **No** reescribir el emisor WASM actual.
- **No** traducir WASM a LLVM (`wasm2llvm`); el AOT baja desde el AST tipado/CIR.
- **No** implementar GC móvil, async/await, callbacks C→CLS ni AVR en v1.
- **No** prometer paridad de sandbox nativo: AOT es desktop/trusted.
- **No** hacer que `clx` linkee LLVM por defecto; AOT es una feature opcional.

## 2. Estado actual

### Pipeline

```
.clsx
  -> Lexer/Parser            cls-core/src/frontend
  -> TypeChecker estricto    cls-core/src/middleware/typeck
  -> imports + span_shift    cls-jit/src/{resolve,engine}.rs
  -> flatten                 cls-jit/src/flatten.rs
  -> WasmBackend             cls-core/src/backend/wasm
  -> WASM                    wasm-encoder + fusión de cls-internals
  -> wasmtime/wasmi          cls-jit/src/{wasmtime_rt,wasmi_rt}.rs
```

Hechos relevantes:

- El contrato typeck→backend es `HashMap<Span, Type>` (`TypeChecker::type_map()`).
- El emisor WASM tiene ~14.800 líneas y emite instrucciones `wasm-encoder` directamente desde el AST.
- `cls-internals` es un sub-crate `#![no_std]` compilado a `wasm32-unknown-unknown` y fusionado dentro del módulo.
- `cls-jit/src/host.rs` contiene ~80 host functions genéricas sobre `HostCtx`.
- El FFI usa `libloading` + `libffi` (`cls-runtime/src/native_backend.rs`), con imports `env.<sym>__<sig>@<lib>`.
- `clx build` **no compila**: empaqueta fuente en `.clsapp`.
- No existe nodo wasm/browser en el workspace.

### Baseline de tests

Con `--features wasmi-runtime`: **161 tests PASS, 0 FAIL** (76 `cls-core` + 12 `clx` + 30 `cls-runtime` + 21 `cls-internals` + 5 `clxb` + 17 `cls-jit`). Los 160 originales no incluían el test nuevo de `clx setup`.

La suite JIT reportada como `30 PASS / 62 FAIL` es un artefacto de CRLF en los `.expect`; normalizando da **92/92** en `units/` y **24 PASS + 1 SKIP** en `availible/`. Ver [`TESTING_CI.md`](TESTING_CI.md).

## 3. Arquitectura target

```
                         cls-core
                （AST, Type, Span, Target, typeck）
                 /          |             \
                /           |              \
     cls-backend-api   cls-compile-driver   cls-runtime-abi
        |     |             |                   |
        |     |             |                   |
        |  cls-backend-wasm-portable -------- cls-runtime-host
        |     |             |                   |
        |     |          cls-jit                |
        |     |      （portable + wasmtime）     |
        |     |             |                   |
        |     |      clx / clxr / clxb          |
        |     |                                 |
        |  cls-backend-aot-stack                 |
        |     |                                 |
        |  cls-aot-runtime ----------------------+
        |           |
        +------ clx (feature `aot`) / futuro clxw (sólo portable)
```

Reglas de aristas:

- `cls-backend-api` no depende de ningún backend, wasmtime, wasmi, inkwell ni `cls-jit`.
- `cls-backend-wasm-portable` no depende de wasmtime, wasmi ni inkwell.
- `cls-backend-aot-stack` no depende de wasm-encoder, wasmparser, wasmtime, wasmi ni `cls-internals`.
- `cls-jit` no depende de `cls-backend-aot-stack`.
- `nodos/clx` depende de ambos backends sólo con `--features aot`.
- Un futuro `nodos/clxw` (browser) depende sólo del portable; jamás de `cls-jit` ni AOT.
- `cls-aot-runtime` no depende de inkwell/LLVM; el compilador AOT emite objeto, el runtime sólo ejecuta.

## 4. CIR: IR tipado y depurable

### Por qué

El emisor WASM mezcla semántica y codificación: coerciones, layouts, tags, dispatch de magics, closures, excepciones y strings están entrelazados con `wasm_encoder`. Un backend LLVM que camine el AST duplicaría esas decisiones y divergiría. CIR centraliza:

- tipos y representaciones (`Ty`, `Repr`);
- coerciones explícitas (`Cast`, boxeo de uniones);
- layouts y offsets (`FieldRef`, `AccessWidth`);
- resolución de símbolos y llamadas (`Callee`);
- control de flujo y `finally`;
- spans y locations para debug info.

### Principios

1. **Tipado y resuelto:** cada valor tiene `Ty`; cada llamada tiene `Signature`; cada campo tiene offset/ancho.
2. **Estructurado, no SSA:** locales mutables y `Place`; el CFG se deriva para LLVM.
3. **Sin azúcar:** `match`, `foreach`, `switch`, `with`, ternario, `if`-expr, destructuring, compound assignment, interpolación y CMX se bajan en CIR.
4. **Spans desde el origen:** cada nodo lleva `Span`; `SourceMap` resuelve archivo y offset `100000*n`.
5. **Backends sin AST:** una vez construido CIR, los backends no consultan `types_by_span` ni resuelven nombres.

### Esquema mínimo

```rust
pub struct CirModule {
    pub sources: SourceMap,
    pub strings: StringPool,
    pub funcs: Vec<Function>,
    pub globals: Vec<Global>,
    pub imports: Vec<ImportDecl>,
    pub exports: Vec<Export>,
    pub options: CirOptions,
}

pub struct Function {
    pub id: FuncId,
    pub name: String,
    pub symbol: String,
    pub sig: Signature,
    pub params: Vec<LocalId>,
    pub locals: Vec<Local>,
    pub body: Block,
    pub span: Span,
}

pub enum Stmt {
    Declare { local: LocalId, init: Option<Expr>, span: Span },
    Assign { place: Place, value: Expr, span: Span },
    Eval { value: Expr, span: Span },
    If { cond: Expr, then_: Block, else_: Option<Block>, span: Span },
    While { cond: Expr, body: Block, id: LoopId, span: Span },
    Loop { body: Block, id: LoopId, span: Span },
    SwitchInt { value: Expr, cases: Vec<(i64, Block)>, default: Block, span: Span },
    Block { label: Option<LabelId>, result: Option<LocalId>, body: Block, span: Span },
    Yield { target: LabelId, value: Option<Expr>, span: Span },
    Try { body: Block, catch: Option<Catch>, finally: Option<Block>, span: Span },
    Return { value: Option<Expr>, span: Span },
    Break { target: LoopId, span: Span },
    Continue { target: LoopId, span: Span },
    Throw { msg: Expr, span: Span },
}

pub enum Expr {
    Const(Const),
    Load { place: Place, ty: Ty, span: Span },
    AddrOf { place: Place, span: Span },
    Alloc { size: Expr, align: u32, span: Span },
    Bin { op: BinOp, lhs: Box<Expr>, rhs: Box<Expr>, ty: Ty, span: Span },
    Cmp { op: CmpOp, lhs: Box<Expr>, rhs: Box<Expr>, ty: Ty, span: Span },
    Cast { kind: CastKind, value: Box<Expr>, from: Ty, to: Ty, span: Span },
    Call { callee: Callee, args: Vec<Expr>, results: Vec<Ty>, span: Span },
    Project { value: Box<Expr>, index: u32, ty: Ty, span: Span },
}

pub enum Callee {
    Direct(FuncId),
    Indirect { table: TableId, slot: Expr, sig: Signature },
    Runtime(RtSymbol),
    Host(HostFn),
    Native(NativeId),
}
```

### Lowering

- **Fase 2 (AOT MVP):** escalares, control de flujo, llamadas directas, locales, `print`.
- **Fase 4a:** strings, arrays, records, tuples, `Alloc`, `Place::Index`, CMX.
- **Fase 4b:** FFI (`Native`), CMX componentes, spreads.
- **Fase 4c:** clases/vtables, enums, closures, `Try/Throw`, magics.
- **Fase 5:** pases de `finally`, trace, validación y paridad.

### Validación

`cir::validate` debe rechazar, con span, antes de emitir:

- locales no declarados o tipos incompatibles;
- `Break/Continue/Yield` con target inexistente;
- `Try` mal formado o `Throw` sin payload;
- llamadas con aridad/firma incompatible;
- `FieldRef` con owner/ancho inválido;
- `Place::Index` sin bounds check insertado por lowering;
- `Ty::ErasedGeneric` sin `Cast` en la frontera;
- operaciones no soportadas por el backend elegido.

## 5. Crates y responsabilidades

| Crate | Rol | Dependencias permitidas | Prohibidas |
|---|---|---|---|
| `cls-backend-api` | `BackendCompile`, request/artifact, `ExportSig`/`TypeDesc`, errores | `cls-core`, `serde` | backends, wasmtime, inkwell, `cls-jit` |
| `cls-compile-driver` | lexer/parser/imports/span_shift/typeck/flatten/fingerprint | `cls-core`, `cls-backend-api` | backends, runtimes |
| `cls-runtime-abi` | layouts, tags, tamaños, constantes de ABI, `SourceMap` | — | backends, runtimes |
| `cls-runtime-host` | `HostState`, `HostCtx`, cuerpos `host_*`, `OutputSink` | `cls-runtime`, `cls-backend-api`, `cls-runtime-abi` | wasmtime, inkwell |
| `cls-backend-wasm-portable` | AST tipado → WASM; fusión de internals | `cls-core`, `cls-backend-api`, `cls-runtime-abi`, `wasm-encoder`, `wasmparser`, `cls-internals` | wasmtime, wasmi, inkwell |
| `cls-backend-aot-stack` | CIR → LLVM IR → objeto; debug info; targets | `cls-core`, `cls-backend-api`, `cls-runtime-abi`, `inkwell` (opcional) | wasm-encoder, wasmparser, wasmtime, wasmi |
| `cls-aot-runtime` | arena, pool, shadow stack, EH, FFI, host, entrypoint, linker/loader | `cls-backend-api`, `cls-runtime`, `cls-runtime-host`, `libloading`, `libffi` | inkwell, llvm-sys, wasmtime |
| `cls-jit` | fachada desktop: driver + portable + wasmtime/wasmi | `cls-compile-driver`, `cls-backend-api`, `cls-backend-wasm-portable`, `cls-runtime-host`, `wasmtime` | `cls-backend-aot-stack` |
| `nodos/clx` | CLI desktop; default portable; `--features aot` agrega AOT | `cls-jit`, `cls-backend-api`; AOT opcional | — |
| `nodos/clxb`, `nodos/clxr` | embedding/runtime portable | `cls-jit` | AOT, inkwell |
| `nodos/clxw` (futuro) | browser/wasm | `cls-compile-driver`, `cls-backend-api`, `cls-backend-wasm-portable` | `cls-jit`, wasmtime, AOT, inkwell |

### Movimientos de código

| Actual | Destino | Fase |
|---|---|---|
| `cls-core/src/backend/wasm/**` | `cls-backend-wasm-portable/src/**` | F1/F3 |
| `cls-core` deps `wasm-encoder`/`wasmparser`/`cls-internals` | `cls-backend-wasm-portable` | F1/F3 |
| `cls-jit/src/{flatten,resolve}.rs` | `cls-compile-driver` | F1 |
| `cls-jit/src/{host,state}.rs` | `cls-runtime-host` | F1 |
| `ExportSig`/`TypeDesc` | `cls-backend-api` | F1 |
| `layout.rs`/`types.rs` (tags/tamaños) | `cls-runtime-abi` | F1 |
| nuevo | `cls-backend-aot-stack`, `cls-aot-runtime` | F2/F3 |

`cls-core` puede conservar el emisor WASM durante F0–F2 y moverlo en F3, para no romper el JIT mientras se construye la API.

## 6. `BackendCompile`

Ver [`BACKEND_API.md`](BACKEND_API.md) para la firma completa. Resumen:

```rust
pub trait BackendCompile: Send + Sync {
    fn id(&self) -> BackendId;
    fn capabilities(&self) -> BackendCapabilities;
    fn validate(&self, req: &BackendRequest<'_>) -> Vec<Diagnostic> { Vec::new() }
    fn compile(&self, req: &BackendRequest<'_>) -> Result<CompileArtifact, BackendError>;
}
```

- Entrada: AST aplanado, `TypeMap`, módulos/fuentes, `Target`, `CodegenTarget`, opciones, host surface, source map, unit.
- Salida: `WasmArtifact { bytes, string_pool }` o `NativeArtifact { object, format, ir, symbols, has_debug_info }`, más `exports` y metadata.
- Errores con `span` real; nunca `1:1` por defecto.
- `validate` permite que `clx check --backend=aot` reporte “no soportado” sin pagar LLVM.

## 7. Fases y gates

### F0 — Baseline y decisión (1–2 semanas)

- ADR con memoria, EH, ABI, targets, toolchain y rollback.
- Spike `cls-aot` que emite `return 42` + `print` en Win/Linux/macOS.
- Arreglar CRLF de la suite JIT y fijar baseline reproducible.
- CI mínimo con guard “portable sin LLVM”.

**Gate:** el spike ejecuta nativo en los 3 SO; baseline 161 tests + 92/92 + 24/1.

### F1 — API y seams (2–3 semanas)

- Crear `cls-backend-api`, `cls-compile-driver`, `cls-runtime-host`, `cls-runtime-abi`.
- `WasmPortableCompile` envuelve el emisor actual.
- `--backend wasm|aot` parseado sin confundir el entry.
- Feature-gate de wasmtime en `cls-jit` para un build browser real.
- Extraer `ExportSig`/`TypeDesc`; re-exportar por compatibilidad.

**Gate:** `cargo test` verde; bytes WASM idénticos; `cargo tree` portable sin `inkwell`/`llvm-sys`; `--backend aot` sin feature da error claro.

### F2 — CIR y objetos (3 semanas) — **completado**

- `cls-cir` con módulo/funciones/bloques/locales/instrucciones y spans.
- Lowering escalar + verificador (CFG, dominancia, tipos y firmas).
- `AotStackCompile` con inkwell: `Module::verify`, `TargetMachine`, emisión de
  objeto/IR/bitcode/assembly en memoria.
- `OutputKind::{Object,LlvmIr,Bitcode,Assembly}`.
- 37 programas escalares en `tests/f2_scalar.rs`, determinismo byte a byte y
  validación con `llvm-readobj`.

**Gate:** 30+ programas escalares emiten `.o` válido, determinista y con triple correcto; no se ejecuta todavía. **Cumplido (37).**

### F3 — Runtime y ejecución escalar (4 semanas) — **completado**

- `cls-aot-runtime`: ABI `cls_rt_*`, `print_*`, pow, exit, traps, entrypoint C y
  args opacos (el `String[]` real llega en F4a).
- Link driver (`clang`, con soporte de `AotOptions::linker` y descubrimiento del
  runtime en `target/{debug,release}`/env).
- `clx run --backend aot` y `clx build --backend aot` (feature `aot`).
- Benchmark de arranque nativo p50/p95.
- P2: `INT64_MIN / -1` trap; `INT64_MIN % -1` = 0.

**Gate:** 30+ programas corren nativos con stdout/exit correctos; el ejecutable
no contiene wasmtime/cranelift; arranque medido. **Cumplido (44 programas;
validación completa en Windows, link driver con ramas Linux/macOS).**

### F4a — Memoria y datos (4–6 semanas)

- `Arena32Absolute` con fallback `Arena32Offset`; bump allocator; pool.
- Strings, arrays, records, tuples; `cls-internals` nativo.
- JSON/Value host; CMX básico.

**Gate:** 70–80% de `units/`; 21 tests de internals contra runtime nativo; límites de memoria.

### F4b — FFI y CMX (2–3 semanas)

- FFI AOT con `libloading`/`libffi`; `Cif` cacheado; llamadas indirectas tipadas.
- `CString`, `CRecord`, `CArray`, `CStruct`; 16 args; errores con trace.
- CMX completo y snapshots de templates.

**Gate:** suites FFI/CMX 100%.

### F4c — Clases, enums, closures, EH (3–4 semanas)

- Vtables, `call_indirect`, function values, magics.
- CIR `Try/Throw`; `setjmp/longjmp` desktop; `finally` y salidas abruptas.
- Stack overflow guard y shadow stack.

**Gate:** `trytest`, `13`–`16`, clases/magics y `callable-cmx` con paridad.

### F5 — Paridad y hardening (2–3 semanas)

- Corpus completo: 92 `units` + 24 `availible` + `conformance`, `clsh`, `brainfuck`, `sqlite-orm`, `dns`, `cmx-templates`, `lang-features`.
- Sandbox de memoria/tiempo; ASan/valgrind; fuzzing; reproducibilidad.
- Benchmarks y documentación.

**Gate:** 100% no-network; 0 P0/P1; performance dentro de ±5% de wasmtime; portable intacto.

### F6 — Release y rollback (1–2 semanas)

- Artefactos AOT separados, firmados/notarizados; checksums.
- `AOT_ENABLED=false` como kill switch.
- Soak de 2 semanas; rollback drill; docs actualizadas.

**Gate:** release portable sin LLVM; AOT firmado; rollback probado; `--backend wasm` sigue disponible.

## 8. Riesgos principales

| Riesgo | Impacto | Mitigación |
|---|---|---|
| Toolchain LLVM en Windows (sin `llvm-config`/libs estáticas) | Alto | Compilar LLVM 23.1.6 desde fuente o build verificado; `clx doctor --aot`; CI Linux/WSL como fallback |
| Divergencia ABI con WASM | Alto | `cls-runtime-abi` único; `Arena32Absolute`; tests diferenciales; no tocar layouts sin actualizar ambos |
| Duplicar semántica en AOT | Alto | CIR + `cls-runtime-host` + paridad obligatoria; el emisor WASM es el oráculo |
| Excepciones/`finally`/trace | Alto | `setjmp/longjmp` + pase `exits`; tests desde F3; modo trap en MCU |
| `cls-internals` wasm32-only | Alto | cfg nativo, `__cls_alloc` en `cls-rt`, 21 tests |
| Sandbox nativo | Alto | AOT sólo desktop/trusted; documentar; proceso separado/Job Objects/seccomp |
| CRLF en suite JIT | Medio | Normalizar runners/`.expect`; gate de CI |
| Tamaño de `clx` con LLVM | Medio | `cls-aot` separado o feature opcional; no linkear LLVM en el runtime |
| Versiones LLVM/inkwell | Medio | Pin exacto (`=0.11.0`, `=231.0.2`, LLVM 23.1.6); actualizar 1–2 veces/año |
| MCU (i64/f64, sin allocator/FFI) | Medio | Perfil MCU posterior; `no_std`, arena estática, `-Os`, sin CMX/JSON/FFI |

## 9. Definición de done (AOT-3)

1. `trait BackendCompile` con `WasmPortableCompile` y `AotStackCompile`, ambos compilando el mismo corpus.
2. `clx` desktop usa portable por default y AOT con `--backend aot`/`--features aot`.
3. Un futuro nodo wasm sólo puede depender del portable; guard de `cargo tree`.
4. Paridad 100% del corpus no-network: stdout, exit code, errores, spans y frames.
5. FFI, CMX, clases, enums, closures y excepciones con paridad.
6. Runtime nativo sin wasmtime; AOT no aparece en el binario portable.
7. Debug info DWARF/CodeView + pretty-printers + shadow stack.
8. Benchmarks: arranque ≤20 ms p50; runtime ±5% vs wasmtime; build AOT ≤5 s típico.
9. Release AOT separado, firmado y con rollback probado.
10. Documentación actualizada: arquitectura, CLI, testing, seguridad y limitaciones MCU.
