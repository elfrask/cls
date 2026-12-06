# Testing, CI y rollback

## 1. Baseline actual

### 1.1 Tests por crate

Con `--features wasmi-runtime`:

| Crate | Tests | Resultado |
|---|---:|---|
| `cls-core` | 76 | PASS |
| `clx` | 15 (13 unit + 2 LSP) | PASS |
| `cls-runtime` | 30 | PASS |
| `cls-internals` | 21 | PASS |
| `clxb` | 5 | PASS |
| `cls-jit` | 17 | PASS |
| **Total** | **164** | **0 FAIL** |

> El total era 160 antes de F1; `clx setup` suma 1 y los 3 tests de
> `--backend` suman 3 (164). Los crates AOT agregan tests propios:
> `cls-toolchain` 37, `cls-backend-api` 2, `cls-backend-wasm-portable` 7,
> `cls-aot-runtime` 3, `cls-cir` 21 y `cls-backend-aot-stack` 15 (sin feature)
> / 23 + 1 ignored (con `--features inkwell`).
>
> F2 agrega `tests/f2_scalar.rs`: 37 programas escalares, objeto determinista,
> triple correcto, `llvm-readobj` y salidas IR/bitcode/assembly.
>
> F3 agrega `tests/f3_execute.rs`: 44 programas ejecutados nativos (37 de F2 +
> 7 de formato/pow/división signed/resto overflow), traps, símbolo `cls_entry`,
> ausencia de wasmtime/cranelift y benchmark de arranque p50/p95. El runtime se
> compila on-demand con `cargo build -p cls-aot-runtime`.

Comandos:

```powershell
cargo test -p cls-core
cargo test -p clx
cargo test -p cls-runtime -p cls-internals -p clxb
cargo test -p cls-jit --features wasmi-runtime
```

Sin `wasmi-runtime`, `cargo test -p cls-jit` deja 1 FAIL conocido (`host_call_wasmi`). No usar `cargo test --workspace` “pelado” como gate.

### 1.2 Suite JIT y el bug de CRLF

El baseline reportado `30 PASS / 62 FAIL` en `units/` **no es una regresión del lenguaje**. Es un artefacto de infraestructura:

- En el checkout Windows, 62 `.expect` de `units/` y 24 de `availible/` tienen CRLF.
- El runner compara `Get-Content -Raw $expect` contra la salida capturada, sin normalizar (`examples/test/jit-test/run-tests.ps1:96-103`; `run-availible.ps1:49-57`).
- La salida del proceso usa LF; por eso fallan exactamente los archivos con CRLF.
- Normalizando: **92 PASS / 0 FAIL** en `units/`; **24 PASS + 1 SKIP** en `availible/`.

Es P0 para AOT: cualquier comparación byte a byte va a fallar en Windows si no se normaliza.

Acciones:

1. Normalizar `\r\n` → `\n` en ambos lados de la comparación.
2. Agregar `.gitattributes` para `.expect` (`text eol=lf`).
3. Regenerar oráculos si hace falta.
4. Actualizar `docs/desarrollo/testing.md` (dice 85 PASS; el número real normalizado es 92).
5. Correr la suite en CI Windows y Linux.

### 1.3 Benchmarks

Baseline reportado (`examples/test/benchmark-langs/REPORTE-BENCHMARKS.md`):

| Fase | Miss | Cacheada |
|---|---:|---:|
| Frontend | ~2 ms | ~0.4 ms |
| Emit WASM | ~7 ms | — |
| Cranelift | ~60 ms | ~59 ms |
| Store + Linker | 209 ms | ~0.1 ms |
| **Total** | **83 ms** | **76 ms** |

El runner `examples/test/benchmark-langs/runner-bench.ps1:3-5` apunta a una ruta que ya no existe (`examples/audit/benchmark-langs`); corregir antes de usar el baseline.

## 2. Matriz de testing AOT

| Nivel | Qué | Dónde | Herramienta | Criterio |
|---|---|---|---|---|
| CIR | Lowering, tipos, spans, CFG, locales | `cls-cir/tests`, `cls-backend-aot-stack/tests/ir_*` | `cargo test` | Cada nodo soportado; verificador rechaza IR malformado; sin panic |
| Objeto | IR válido, triple, símbolos, relocs | `cls-backend-aot-stack/tests/object_*` | `module.verify()`, `object`, `llvm-readobj` | 30 programas escalares; objeto válido/determinista |
| Ejecución | Link y run nativo | `cls-backend-aot-stack/tests/f3_execute.rs` + `cls-aot-runtime` | `Command` | 44 programas; stdout/exit; sin wasmtime |
| Paridad | JIT vs AOT vs `.expect` | `examples/test/aot-parity/` | runner propio | 100% no-network; mismos errores/spans/frames |
| FFI | Escalares, strings, `CRecord`, `CArray`, `CStruct`, 16 args, floats | `units/ffi-*`, `jit-examples/ffi-*` | paridad + `run-jit.ps1` | Todo pasa en ambos; DLL/símbolo ausente da error con trace |
| CMX | Render, props, children, spread, componentes | `units/b8-cmx`, `cmx-*`, `examples/cmx-templates` | paridad + snapshots | Salida idéntica |
| Excepciones | `try/catch/finally`, anidado, throw, div0, OOB, overflow | `units/trytest`, `availible/13..16` | paridad + asserts | Mismo mensaje, span, frames y exit |
| Internals | `__intr_*` nativos y layouts | `cls-internals/tests` + nativo | `cargo test` | 21/21 contra runtime nativo |
| Módulos | Flatten, `when`, exports, aislamiento | `units/mod-*`, `modules-isolation` | paridad + `clx check` | Mismo grafo/salida; target correcto |
| Sandbox | Memoria, timeout, OOM, stack | casos nuevos | proceso + watchdog | Error limpio, exit != 0, sin crash del host |
| Caché | Clave, header, versionado, corrupción | `cls-aot-runtime/tests/cache_*` | ida/vuelta | Artefacto incompatible se rechaza |
| Benchmarks | Arranque, runtime, build | `bench-aot.ps1` | hyperfine/stopwatch | Arranque p50 ≤20 ms; runtime ±5% |
| Portable | AOT no contamina wasm32 | CI | `cargo tree`, build wasm32 | Sin `inkwell`/`llvm-sys`; wasmi smoke |
| Embedding | `clxb` sin regresión | `nodos/clxb/tests/embed.rs` | `cargo test -p clxb` | 5/5; AOT de `clxb` fuera de v1 |

### 2.1 Contrato de paridad

Comparar:

1. **stdout** byte a byte, normalizando sólo `\r\n` → `\n`.
2. **exit code** exacto.
3. **stderr** normalizado: ANSI, rutas temporales, direcciones, duraciones; comparar clase de error, mensaje, `archivo:línea:col`, caret y frames.
4. **`.expect`** como tercer oráculo.
5. Casos especiales: `expectedErrors`, `rangeChecks`, args de app, `libmod` SKIP.
6. Entorno limpio: `HOME`/`USERPROFILE` temporal, sin caché, sin `CLS_JIT_TIMING`/`CLS_DUMP_WAT`.

Errores obligatorios:

- `throw` no capturado, `try/catch`, `finally`, anidado.
- División por cero, índice fuera de rango, stack overflow.
- FFI: DLL inexistente, símbolo inexistente, aridad/ABI inválida, `CString` con bytes no UTF-8.
- Typeck/sintaxis: mismos mensajes que el frontend compartido; AOT no debe emitir si el typeck falla.

### 2.2 Gates de performance

| Métrica | Gate |
|---|---|
| Arranque AOT `hello`/`fib(20)` | p50 ≤20 ms, p95 ≤35 ms |
| Runtime `bench_fib`/`bench-realistic` | ±5% vs wasmtime en mediana |
| Build AOT típico | ≤5 s; cacheado ≤1 s |
| Tamaño binario | presupuesto por release; documentar |
| Memoria | ≤1 GiB por defecto; OOM limpio |

Metodología: `hyperfine --warmup 3 --runs 20` o `Measure-Command` con 20 reps; mismo job/runner para comparar; guardar `benchmarks/aot-baseline.json`.

## 3. CI

### 3.1 Estado actual

- `.github/workflows/native.yml`: sólo compila el shim de argon2 en Windows/Linux/macOS; **no corre tests**.
- `.github/workflows/release.yml`: se dispara en `releases`; `cargo build --release --workspace` y smoke de `clx`/`clxr`; **no corre tests**; no publica macOS.
- No hay workflow de PR que valide el workspace.

### 3.2 Workflows propuestos

**`ci.yml` (push/PR)**

| Job | Runner | Contenido | Timeout |
|---|---|---|---|
| `portable` | ubuntu-22.04, windows-2022, macos-14 | tests por crate; JIT con `wasmi-runtime`; suite normalizada; `cargo build --workspace --exclude cls-backend-aot-stack` | 45 min |
| `browser-wasm` | ubuntu-22.04 | `rustup target add wasm32-unknown-unknown`; build portable; wasmi smoke; guard LLVM | 15 min |
| `aot` | matriz 3.3 | `cargo test -p cls-backend-aot-stack --features aot`; `cargo build -p clx --features aot`; smoke AOT | 60 min |
| `parity` | Linux + Windows | corpus `units/` + `availible/` + diferenciales | 60 min |
| `bench` | Linux, schedule/manual | `bench-jit.ps1` + `bench-aot.ps1` + `runner-bench.ps1`; JSON | 45 min |

**`release.yml` (rama `releases`)**

- Tests portable + smoke JIT antes del build.
- Portable: `cargo build --release --workspace --exclude cls-backend-aot-stack`.
- AOT: job separado `cargo build --release -p clx --features aot`, matriz Windows/Linux/macOS, firma/notarización, artefactos propios.
- Smoke:
  ```powershell
  clx run --backend aot scripts/release-smoke.clsx
  clx build --backend aot scripts/release-smoke.clsx -o dist/smoke-aot
  ```

### 3.3 LLVM en CI

| Target | Runner | LLVM | Notas |
|---|---|---|---|
| x86_64 Windows | windows-2022 | 23.1.6 | `lld-link`; build de LLVM o prebuilt verificado |
| x86_64 Linux | ubuntu-22.04 | 23.1.6 | `llvm-23-dev`; glibc baseline |
| aarch64 macOS | macos-14 | 23.1.6 | Homebrew `llvm@23`; codesign/notarize |
| wasm32 | ubuntu-22.04 | — | portable, sin LLVM |

Instalación:

```yaml
- uses: KyleMayes/install-llvm-action@v2
  with:
    version: "23.1.6"
- run: echo "LLVM_SYS_231_PREFIX=${{ steps.llvm.outputs.llvm-path }}" >> "$GITHUB_ENV"
```

Alternativas: `apt-get install llvm-23-dev clang-23 lld-23`, `brew install llvm@23`, o build desde fuente cacheado.

Fijar:

- `inkwell = "=0.11.0"` con `llvm23-1`.
- `llvm-sys = "=231.0.2"`.
- `rust-toolchain.toml` (hoy no existe).
- `Cargo.lock` versionado.

### 3.4 Caché y aislamiento

- `Swatinem/rust-cache@v2` con clave OS/target/feature/hash de `Cargo.lock`/Rust.
- `CARGO_TARGET_DIR=target-aot` para AOT; separado de `target/`.
- Cachear descarga de LLVM; no cachear `/usr/lib/llvm-*` entre versiones.
- `~/.cache/cls` sólo en jobs de paridad/bench con `HOME` controlado; tests con caché vacía.

### 3.5 Guards

```bash
# Portable sin LLVM
cargo tree -p clx --no-default-features -e normal | grep -E 'inkwell|llvm-sys' && exit 1

# AOT sin WASM
cargo tree -p cls-backend-aot-stack | grep -E 'wasm-encoder|wasmparser|wasmtime|wasmi|cls-internals' && exit 1

# Browser sin wasmtime/LLVM
cargo tree -p clxw --target wasm32-unknown-unknown | grep -E 'wasmtime|inkwell|llvm-sys' && exit 1
```

### 3.6 Artefactos

- Portable: `cls-<os>-v<version>-<sha>.zip`, `modules-...zip`.
- AOT: `dist/aot/<os>-<arch>/` con `clx[.exe]`, `clxr[.exe]` si aplica, `clxaot`, ejemplo, `SHA256SUMS`, `aot-manifest.json` (`{llvm, triple, abi, rust, commit}`).
- Tests: JUnit XML; benchmarks JSON/CSV.
- Retención 14 días PR, 90 días release.

## 4. Rollback

### 4.1 Flags

**Compile-time**

```toml
# nodos/clx/Cargo.toml
[features]
default = []
aot = ["dep:cls-backend-aot-stack", "dep:cls-aot-runtime", "cls-backend-aot-stack/aot"]
```

**Runtime**

```text
clx run --backend wasm app.clsx
clx run --backend aot  app.clsx -- args
clx build --backend aot -o dist/app
```

- Default: `wasm`.
- `CLS_BACKEND=wasm|aot`.
- `CLS_AOT=0` kill switch.
- `CLS_AOT_STRICT=1` prohíbe fallback silencioso.
- `compiler.backend` en `cls.json` (nuevo).

Precedencia: CLI > env > `cls.json` > default.

### 4.2 Política de fallback

| Situación | Comportamiento |
|---|---|
| `clx` sin feature AOT y `--backend aot` | Error claro “recompilá con `--features aot`”; exit 1 |
| `--backend aot` explícito y falla | Error; no ejecutar WASM oculto |
| `CLS_BACKEND=aot`/`cls.json` y falla | Fallback a wasm con warning, salvo `CLS_AOT_STRICT=1` |
| Artefacto AOT con ABI/triple/LLVM distinto | Rechazar, borrar caché, recompilar |
| Caché corrupta | `clx clean --all`; nunca ejecutar a ciegas |
| wasm32/browser | AOT no existe; siempre portable |

### 4.3 Rollback operativo

1. `AOT_ENABLED=false`: el job AOT se saltea; se publican sólo portables.
2. Artefactos AOT separados; nunca sobrescribir el portable.
3. Header `CLSAOT` con `abi_version`, `triple`, `llvm_version`, `backend_hash`, `trace_calls`; mismatch invalida.
4. `--backend wasm` se mantiene por al menos 2 releases después de cualquier cambio de default.
5. Rollback drill en F6: desactivar AOT, rebuild portable, smoke, verificar rechazo de AOT viejo.
6. Semver: AOT entra como feature minor; cambio de default es minor/major, nunca patch.

## 5. P0 — tareas bloqueantes

| ID | Tarea | Archivos | Aceptación |
|---|---|---|---|
| P0-1 | Normalizar CRLF en runners/`.expect` | `run-tests.ps1:96-103`, `run-availible.ps1:49-57`, `.gitattributes` | 92/92 + 24/1 en Windows y Linux |
| P0-2 | CI portable + guard sin LLVM | `.github/workflows/ci.yml`, `scripts/check-portable.ps1` | `cargo tree` portable sin `inkwell`/`llvm-sys` |
| P0-3 | Feature-gate wasmtime/wasmi | `cls-jit/Cargo.toml`, `lib.rs`, `engine.rs` | wasm32 compila sólo wasmi; desktop wasmtime |
| P0-4 | Parseo de `--backend` | `run.rs`, `build.rs`, `test.rs`, `main.rs`, `clxr` | `--backend aot` no se confunde con entry; sin feature da error claro |
| P0-5 | Skeleton `cls-backend-aot-stack` + workspace | `Cargo.toml`, `cls-backend-aot-stack/*` | Build portable no compila LLVM; sin feature compila stub |
| P0-6 | ADR y plan | `agent-context/aot-3/*` | Decisiones de memoria/EH/ABI/targets aprobadas |
| P0-7 | Runner de paridad | `examples/test/aot-parity/*` | Corre JIT/AOT, normaliza stderr, JSON, 30 casos |
| P0-8 | Arreglar runner de benchmarks + AOT | `runner-bench.ps1:3-5`, `bench-aot.ps1` | Ruta correcta; baseline guardado |
| P0-9 | CI AOT con LLVM | `.github/workflows/ci.yml`, `rust-toolchain.toml` | 3 OS; tests + smoke AOT |
| P0-10 | Header/versionado de artefacto | `cls-aot-runtime/src/artifact.rs`, cache | Artefacto incompatible rechazado; test de corrupción |
| P0-11 | Release excluye AOT del portable | `release.yml`, `release-pack.sh` | Portable sin LLVM; smoke JIT/AOT separados |
| P0-12 | Documentar seguridad AOT | `docs/guia/configuracion.md`, `cli.md`, `instalacion.md` | AOT desktop/trusted; browser portable |

## 6. Criterios de aceptación globales

1. **No regresión WASM:** 161 tests con `wasmi-runtime`; 92/92 + 24/1 suite JIT.
2. **Portable limpio:** `cargo tree -p clx --no-default-features` sin `inkwell`/`llvm-sys`; wasm32 sin wasmtime.
3. **Paridad AOT:** 100% corpus no-network; mismo stdout/exit/errores/spans/frames.
4. **Performance:** arranque p50 ≤20 ms; runtime ±5% vs wasmtime; build dentro de presupuesto.
5. **Seguridad:** AOT no se ofrece para browser/untrusted; sandbox de memoria/tiempo probado; docs explícitas.
6. **Release:** AOT firmado/notarizado, separado del portable; rollback probado; `--backend wasm` disponible.
