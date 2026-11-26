# aot-parity - arnés de paridad JIT/wasm vs AOT

Arnés de QA que compara la salida del backend **wasm** (el JIT actual de CLS:
CLS -> WASM -> wasmtime) contra los oráculos `.expect` de la suite JIT, y deja
cableado el backend **AOT** para cuando exista. No modifica `cls-core`,
`cls-jit`, `nodos` ni los tests existentes: sólo lee la suite y reporta.

## Contenido

| Archivo | Rol |
|---|---|
| `run-parity.ps1` | Corre `units/` y `availible/`, compara contra `.expect`, aplica metadata especial y resume. |
| `cases.json` | Metadata por caso: `expectedErrors`, `args`, `regex`, `skip`, `skipOnStderrRegex`. |
| `run-projects.ps1` | Smoke de proyectos/examples representativos con entry autónomo. |
| `results.json` | Salida de `run-parity.ps1 -Json` (se regenera). |
| `projects-results.json` | Salida de `run-projects.ps1 -Json` (se regenera). |
| `BASELINE.md` | Resultados reales medidos en esta máquina. |

## Build aislado

Para no chocar con otros agentes/procesos que usan `target/`, el arnés usa
`target-parity/`:

```powershell
$env:CARGO_TARGET_DIR = "target-parity"
cargo build --bin clx
```

El binario esperado es `target-parity\debug\clx.exe`. Si no existe, los
scripts salen con código 2 y muestran este comando.

## Uso

```powershell
# Baseline wasm: units + availible, comparación contra .expect + JSON.
powershell -File examples\test\aot-parity\run-parity.ps1 -Backend wasm -Json

# Sólo units/.
powershell -File examples\test\aot-parity\run-parity.ps1 -Unit

# Un caso o una familia (substring o wildcard).
powershell -File examples\test\aot-parity\run-parity.ps1 -Filter a1
powershell -File examples\test\aot-parity\run-parity.ps1 -Filter "availible/*cmx*"

# AOT (hoy no implementado: SKIP, exit 0).
powershell -File examples\test\aot-parity\run-parity.ps1 -Backend aot
powershell -File examples\test\aot-parity\run-parity.ps1 -Backend both -Json

# Smoke de proyectos (agrega -Json para projects-results.json).
powershell -File examples\test\aot-parity\run-projects.ps1
powershell -File examples\test\aot-parity\run-projects.ps1 -Filter cmx -Json
```

### Parámetros de `run-parity.ps1`

| Parámetro | Default | Descripción |
|---|---|---|
| `-Backend` | `wasm` | `wasm`, `aot` o `both`. `wasm` ejecuta el JIT actual. |
| `-Filter` | `""` | Substring case-insensitive sobre `<suite>/<archivo>.clsx`, o wildcard `-like`. |
| `-Unit` | off | Restringe la ejecución a `units/` (por defecto corre units + availible). |
| `-Json` | off | Escribe `results.json` en este directorio. |
| `-TimeoutSeconds` | `60` | Timeout por caso; al vencer marca FAIL (kill del proceso). |

`run-projects.ps1` acepta `-Filter`, `-Json` y `-TimeoutSeconds` (default 300).

## Estado actual (2026-11-26)

- `-Backend wasm`: **116 PASS, 0 FAIL, 1 SKIP** (92/92 units + 24/1 availible),
  exit 0.
- `-Backend aot`: **0 PASS, 0 FAIL, 117 SKIP**, exit 0 (AOT no implementado).
- `-Backend both`: wasm 116/0/1 + aot 117 SKIP, exit 0.
- `run-projects.ps1`: **6 PASS, 3 FAIL, 4 SKIP**. Los 3 FAIL
  (`lang-features`, `conformance`, `brainfuck`) son un bug preexistente de
  resolución de librerías nativas (path relativo a la raíz duplicado contra la
  raíz del proyecto), ajeno a AOT. Detalle y paths exactos en `BASELINE.md`.

## Criterios de PASS/FAIL/SKIP

La política replica `examples/test/jit-test/run-tests.ps1` y
`run-availible.ps1`, con una diferencia deliberada: **se normaliza CRLF -> LF
en ambos lados** antes de comparar. Esto elimina los falsos FAIL de Windows
cuando el `.expect` fue generado con CRLF y `clx` emite LF.

| Situación | Resultado |
|---|---|
| stdout normalizado == `.expect` normalizado | PASS |
| `expectedErrors: true` | PASS sólo si `exit != 0` y `stderr` no está vacío. |
| `regex` | PASS si stdout matchea el patrón (tests no deterministas). |
| `skip` en metadata | SKIP con la razón (ej. `libmod` no tiene `main`). |
| `b7` sin red | Si la regex falla y stderr parece error de red, SKIP. |
| `.expect` ausente en un caso normal | FAIL (el arnés no crea ni actualiza oráculos). |
| timeout / fallo al lanzar `clx` | FAIL. |
| diferencia de salida | FAIL con la primera línea distinta. |

Código de salida: `0` si no hay ningún FAIL; `1` si hay al menos uno; `2` si
falta el binario o `cases.json`.

### Metadata (`cases.json`)

Las claves son `<suite>/<archivo>.clsx`.

```json
{
  "cases": {
    "units/f64arr.clsx": { "args": ["ola", "mundo"] },
    "units/bench_fib.clsx": { "regex": "fib\\(26\\): 121393" },
    "units/synerr.clsx": { "expectedErrors": true, "description": "..." },
    "availible/libmod.clsx": { "skip": "modulo sin main" }
  }
}
```

Campos soportados: `expectedErrors` (bool), `description` (texto), `args`
(array), `regex` (string), `skip` (string), `skipOnStderrRegex` (string),
`skipReason` (string).

### JSON de resultados

`results.json` es un array; cada elemento tiene exactamente los campos pedidos
más dos auxiliares:

```json
{
  "case": "units/a1.clsx",
  "backend": "wasm",
  "status": "PASS",
  "expected": "...",
  "actual": "...",
  "stderr": "",
  "duration_ms": 123,
  "exit_code": 0,
  "reason": ""
}
```

## AOT

Hoy `clx run` no expone un backend AOT. `run-parity.ps1` hace un probe de
`clx run --help`:

- si encuentra `--aot`, ejecuta con `--aot`;
- si encuentra `--backend`, ejecuta con `--backend aot`;
- si no encuentra ninguno, **todos los casos AOT se marcan SKIP** con
  `AOT no implementado (clx run no expone --aot/--backend)` y el script sale 0.

Con `-Backend both`, primero corre todo wasm y después registra los SKIP de AOT;
los FAIL de wasm siguen siendo el único motivo de exit 1. Cuando el CLI AOT
tenga otra forma, el único punto a ajustar es `Initialize-AotProbe` en
`run-parity.ps1`.

## Proyectos (`run-projects.ps1`)

Corre entries autónomos y valida `exit == 0` + un marcador de éxito en stdout:

- `hello`, `cmx-templates`, `lang-features`, `conformance`, `brainfuck`,
  `sqlite-orm`, `pkgcheck`, `jit-examples/modules`,
  `jit-examples/modules-isolation`.

Se marcan SKIP con razón los entries que no son autónomos porque requieren
argumentos: `clsh` (script `.sh`), `dns` (`offline`/`live`), `scheme`
(`.scm`), `snake` (replay). Los paths se pasan **relativos al CWD de cada
proyecto**, igual que sus `run.ps1`, porque la resolución de extensiones/FFI
depende de esa forma.

`run-projects.ps1` sale 1 si algún proyecto falla (exit != 0 o marcador
ausente), salvo los SKIP. Los tres FAIL actuales son el bug preexistente de
paths nativos descrito en `BASELINE.md`; no se ocultan con SKIP.

## Limitaciones

- `b7` depende de `httpbin.org`: sin red se marca SKIP; con red inestable puede
  fallar legítimamente.
- Los tests FFI (`a11`, `ffi-*`, proyectos con `.dll`) dependen de Windows y de
  las DLLs versionadas en el repo.
- `pkgcheck` hashea 1 MB en CLS puro: puede tardar; el timeout es configurable.
- `run-projects.ps1` valida exit + marcador, no el golden completo de cada
  proyecto (eso lo hacen los `run.ps1` propios de cada ejemplo).
- AOT no se ejecuta porque todavía no existe backend AOT en el CLI.
