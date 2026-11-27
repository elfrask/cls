# AOT-3 — Registro de agentes y estado F0/F1

Este archivo conserva el contexto de los workstreams ejecutados en la rama
`AOT-3`. Cada agente trabajó en un directorio disjunto para evitar conflictos.

## Agentes de análisis (plan)

| Agente | Sesión | Alcance | Resultado |
|---|---|---|---|
| Arquitectura y crates | `ses_de6df3272ffe0CTPys07itv9iK` | Dependencias, acoplamientos, `BackendCompile`, separación de crates | `cls-backend-api`, `cls-backend-wasm-portable`, `cls-backend-aot-stack`, `cls-aot-runtime`; ver `BACKEND_API.md` |
| Features del lenguaje | `ses_de6df326effeFu5pv9ctCNdpsu` | Inventario AST/typeck/emisor y dificultad AOT | `FEATURE_MATRIX.md`; top 10 riesgos; features bloqueantes |
| Backend WASM e IR | `ses_de6df325dffddWHv1fKNg04j3S` | Qué es WASM-específico; diseño CIR | CIR tipado/estructurado; migración incremental; no big-bang |
| Runtime y FFI | `ses_de6df3248ffeXcr94HlWr9F96N` | Host functions, memoria, internals, FFI, excepciones | `RUNTIME_LLVM.md`; arena baja de 2 GiB; `setjmp/longjmp`; libffi cacheado |
| LLVM/inkwell | `ses_de6df3234ffeLsPLRattZSSFHG` | Versiones, build, objetos, DWARF/CodeView, MCU | LLVM 23.1.6 + inkwell 0.11.0; Windows requiere SDK; AVR fuera de v1 |
| Testing/CI | `ses_de6df322fffeouAWiwomqdH6p1` | Baseline, CRLF, paridad, CI, rollback | `TESTING_CI.md`; baseline real 92/92 + 24/1 |

## Agentes de implementación F0/F1

| Agente | Sesión | Alcance | Resultado |
|---|---|---|---|
| LLVM detection/install | `ses_de6a35876ffekajaAurQhODRD1` | `cls-toolchain`: probe multiplataforma, `llvm-config`, headers/libs, plan/descarga/extracción | 36 tests + 1 ignored; detecta `C:\Program Files\LLVM` como toolchain y `sdk_ready=false`; plan Windows 23.1.6 (859.5 MiB) |
| Wrapper portable | `ses_de6a35871ffeRYbkz6zF8a91Ob` | `WasmPortableCompile` sobre `WasmBackend` | 7 tests; compila un `main` mínimo a WASM; object-safe |
| AOT skeleton/spike | `ses_de68155a1ffeXkXKAWbFEnyyWi` | `AotStackCompile`, `AotStatus`, spike LLVM IR → objeto con clang | 10 unit + 1 spike; objeto COFF de 686 B; inkwell queda detrás de feature |
| Paridad wasm | `ses_de6a3586cffeXN1n4aoP5J1fYA` | Arnés `examples/test/aot-parity`, baseline contra `.expect` | 116 PASS / 0 FAIL / 1 SKIP; 6 proyectos PASS, 3 FAIL preexistentes por resolución de DLL, 4 SKIP |
| QA final | `ses_de63bdd85ffe23QVnNH4fObzKR` | Tests base, toolchain, inkwell, paridad wasm, revisión de código | **GO**: 161 PASS base, 56 PASS crates AOT, 12 PASS inkwell, 116/0/1 paridad; sin regresión wasmtime |

## Estado actual

### F0 — completado

- LLVM instalado en `C:\Program Files\LLVM` (clang 23.1.4).
- `clx setup llvm` detecta toolchain, versión, `clang`, `lld-link`, `LLVM-C.dll`.
- Reporta correctamente que falta el SDK (`llvm-config`, headers, libs estáticas).
- Plan de instalación resuelto para LLVM 23.1.6 (`clang+llvm-...windows-msvc.tar.xz`, 859.5 MiB).
- Spike `clang -c spike.ll -o spike.obj` produce COFF válido (686 B).
- Paridad JIT/wasmtime confirmada: **116 PASS / 0 FAIL / 1 SKIP**.

### F1 — API y toolchain completos

- `cls-backend-api` creado y compilando (trait `BackendCompile`, request/artifact/error).
- `cls-backend-wasm-portable` creado; `WasmPortableCompile` compila WASM (7 tests).
- `cls-backend-aot-stack` creado; `AotStackCompile` valida toolchain/SDK, compila IR con inkwell y emite/verifica un módulo de prueba.
- `cls-toolchain` integrado al workspace; `clx setup llvm|aot` funcionando.
- `clx setup llvm --install` instaló LLVM 23.1.6 completo en
  `~/.cls/toolchains/llvm-23.1.6` (llvm-config, headers, LLVM-C.dll).
- **inkwell funciona en Windows**: el SDK oficial no trae zlib/zstd estáticos y
  sus libs estáticas usan rpmalloc (choque de CRT). La solución implementada es
  enlazar dinámicamente `LLVM-C.dll` con `llvm-sys` en modo
  `no-llvm-linking` + `disable-alltargets-init`, compilar los 10 wrappers de
  targets con `cc` y aportar `LLVM-C.lib` desde `build.rs`.
- El test `inkwell_spike` crea un `Context`, un módulo `main`, lo verifica y
  imprime IR correctamente.
- Pendiente: CIR, codegen LLVM real, wiring de `--backend` en `clx run/build`, runtime AOT.

### F2 — CIR y objetos escalares

- Nuevo crate `cls-cir`:
  - `ir.rs`: `Ty`, locales, valores de tres direcciones, terminadores y
    verificador (CFG, alcanzabilidad, dominadores, tipos, aridad/firma de
    llamadas).
  - `lower.rs`: lowering del subset escalar del AST + `TypeMap` a CIR.
- `cls-backend-aot-stack` con feature `inkwell`:
  - `codegen.rs` baja CIR a LLVM IR con inkwell, verifica el módulo, crea el
    `TargetMachine` y emite objeto/IR/bitcode/assembly.
  - `AotStackCompile::compile` ya no devuelve `Unsupported` cuando la feature
    está activa.
  - `NativeArtifact` agrega `bitcode` y `assembly` (aditivo).
- `main` conserva la firma ABI del JIT `(args: String[]) -> int`; el handle de
  `args` viaja como `i64` opaco (leerlo es error hasta F4a).
- Los objetos referencian símbolos `cls_rt_*` que F3 debe implementar:
  `print_{i64,f64,bool,char}`, `print_end`, `panic_div_zero`,
  `pow_{i64,f64}`.
- División/resto entero insertan un chequeo de divisor cero con trap
  (`cls_rt_panic_div_zero`) antes del `sdiv`/`srem`.
- Los shifts enmascaran el contador a 6 bits (`n & 63`) para replicar WASM;
  sin eso LLVM trata `x << 64` como poison.
- **P2 conocido para F3:** `INT64_MIN / -1` y `INT64_MIN % -1` no tienen
  chequeo dedicado. WASM traps en la división y devuelve 0 en el resto; LLVM
  `sdiv`/`srem` es UB en ese caso. Agregar `cls_rt_panic_div_overflow` (div) y
  el caso 0 (rem) al implementar el runtime.
- `&&`/`||` (y `&`/`|` sobre Bool) se bajan con bloques short-circuit, no con
  `select`: preserva los efectos laterales.

Tests y evidencia:

| Suite | Resultado |
|---|---|
| `cargo test -p cls-cir` | **20 PASS** |
| `cargo test -p cls-backend-aot-stack` (sin feature) | **12 PASS** |
| `cargo test -p cls-backend-aot-stack --features inkwell` | **18 PASS** (incluye 38 programas F2) |
| `cargo test -p cls-backend-wasm-portable` | **7 PASS** |
| Paridad wasm (revalidada) | **116 PASS / 0 FAIL / 1 SKIP** |
| `cargo tree -p clx` | sin `inkwell`/`llvm-sys` |
| `cargo tree -p cls-backend-wasm-portable` | sin `wasmtime`/`inkwell`/`llvm-sys` |

La suite `f2_scalar` verifica, para cada programa:

- objeto con magic COFF/ELF/Mach-O correcto;
- triple del host en el IR;
- `main` con firma `i64 (i64)`;
- objeto byte a byte determinista entre dos compilaciones;
- `llvm-readobj --file-headers` acepta el objeto cuando el SDK está disponible;
- `OutputKind::{LlvmIr,Bitcode,Assembly}` produce el artefacto esperado;
- `Executable` falla con un error que apunta a F3.

### Correcciones post-QA (P2)

El QA final encontró cuatro detalles de usabilidad, ya corregidos:

- `clx setup aot --json` ahora emite JSON.
- `clx setup llvm --install --json` exige `--yes` y emite **un solo** JSON
  válido (plan en dry-run, instalación si instala).
- `--prefix` se usa como destino de instalación cuando no hay `--dest`.
- `build.rs` refresca `LLVM-C.dll` si el SDK cambió (`rerun-if-changed`).

Riesgos P2 que quedan documentados, no bloqueantes:

- LLVM 23.1.6 no publica checksum oficial; el instalador calcula y registra el
  SHA256 pero no puede compararlo.
- La extracción delega en `tar`/`Expand-Archive`/`unzip`; no se inspeccionan
  entradas maliciosas (path traversal/symlinks).
- El fallback NSIS ejecuta el `.exe` descargado; sólo se usa si no hay archivo
  SDK y el usuario lo confirma.
- `WasmPortableCompile` todavía devuelve `exports` vacío y `backend_hash: 0`;
  no está cableado a `clx`, así que no afecta el comportamiento actual.

## Hallazgos que no hay que perder

1. **CRLF**: el baseline `30/62` era falso. Normalizando: 92/92 + 24/1.
2. **Windows oficial no es SDK**: el instalador trae clang/lld/LLVM-C, pero no
   `llvm-config`, headers ni libs estáticas. `inkwell` no compila con eso.
3. **`clx setup llvm` debe tratar `sdk_ready=false` como fallo accionable** cuando
   se pide `--require-sdk`; no como éxito.
4. **El FFI actual es lento por llamada** (`Cif::new` por invocación, `Val`
   dinámico, varias `Vec`). Cachear `Cif` y usar wrappers tipados es un quick win
   independiente de AOT.
5. **Tres proyectos fallan por un bug preexistente de rutas de DLLs nativas**,
   no por AOT: el path declarado se concatena dos veces contra la raíz del
   proyecto (`examples/conformance\examples/conformance/...`). Documentado en
   `examples/test/aot-parity/BASELINE.md`.
6. **No existe nodo wasm/browser** en el workspace; el futuro `clxw` debe
   depender sólo del portable.

## Próximos pasos

1. **F3**: `cls-aot-runtime` con arena/allocator, `print_*`, `exit`, trap,
   argumentos y entrypoint; link driver (`lld-link`/`clang`/`rust-lld`).
2. Implementar los símbolos `cls_rt_*` con la semántica del JIT (print
   separado por espacios + newline).
3. Agregar `--backend wasm|aot` a `clx run/build` con fallback explícito.
4. Extraer `cls-compile-driver` y `cls-runtime-host` para compartir pipeline y
   host functions.
5. Copiar/ubicar `LLVM-C.dll` junto al binario AOT o documentar el `PATH` del
   SDK; los tests ya la copian a `target/debug[/deps]`.
6. Mantener `wasmtime` como default estable y ejecutar paridad en cada fase.
