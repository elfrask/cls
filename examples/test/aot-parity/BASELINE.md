# BASELINE - paridad de backends (AOT-3)

Medición real en esta máquina. Generado el **2026-11-26**.

## Entorno

| Dato | Valor |
|---|---|
| Repo | `C:\Users\Frask\Documents\cls` |
| Rama | `AOT-3` |
| Commit | `de1849b` (feat(aot): F0/F1 con setup LLVM, API de backends e inkwell dinamico) |
| OS | Windows (PowerShell 5.1, Desktop) |
| Binario | `target-parity\debug\clx.exe` (41.131.008 bytes) |
| Build | `$env:CARGO_TARGET_DIR='target-parity'; cargo build --bin clx` |
| Resultado build | OK, `Finished dev profile ... in 19m 35s` |

Nota: la primera medición se hizo sobre `30c5e21`; los resultados fueron
revalidados por el QA final sobre `de1849b` (161 tests base PASS, 116/0/1 en
paridad, 6/3/4 en proyectos). El arnés no modifica el core ni el JIT.

## Comando de baseline

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File examples\test\aot-parity\run-parity.ps1 -Backend wasm -Json
```

## Resultado de paridad (wasm)

| Suite | Casos | PASS | FAIL | SKIP |
|---|---:|---:|---:|---:|
| `units/` | 92 | 92 | 0 | 0 |
| `availible/` | 25 | 24 | 0 | 1 |
| **Total** | **117** | **116** | **0** | **1** |

**Exit code: 0.** Se confirma el baseline normalizado esperado:
**92/92 en units + 24 PASS / 1 SKIP en availible**. El SKIP es `libmod.clsx`
(módulo sin `main`, incluido por `22-include`).

- Duración agregada de los 117 casos: **21.497 ms** (promedio 184 ms, máximo
  502 ms en `b7`).
- Casos especiales verificados:
  - 21 `expectedErrors`: todos PASS con `exit != 0` + stderr no vacío.
  - `f64arr.clsx`: PASS con args `["ola", "mundo"]` después de `--`.
  - `bench_fib.clsx`: PASS por regex `fib\(26\): 121393`.
  - `b7.clsx`: PASS por regex `http ok: true` (red disponible; 502 ms).
  - `libmod.clsx`: SKIP por metadata.
- `results.json`: 117 entradas, `PASS=116`, `SKIP=1`, `FAIL=0`.
  Exit codes: 94 casos `0`, 22 casos `1` (21 expectedErrors + `trytest`, que
  valida su salida normal con `.expect` y sale 1), 1 SKIP con `exit_code=null`.

### Por qué fallaba el runner viejo

Los `.expect` están guardados con CRLF (85 de 94 terminan en `0D 0A`) mientras
`clx` emite LF. El arnés normaliza `\r\n -> \n` en ambos lados antes de
comparar. Sin esa normalización aparecen los falsos FAIL de Windows reportados
(62 en units, 24 en availible).

## Modo AOT

`clx run --help` no expone `--aot` ni `--backend`, por lo que el probe deja
`AotSupported = false`.

```powershell
powershell -File examples\test\aot-parity\run-parity.ps1 -Backend aot
```

| Backend | PASS | FAIL | SKIP | Exit |
|---|---:|---:|---:|---:|
| `aot` | 0 | 0 | 117 | 0 |

Todos los casos se marcan `SKIP` con
`AOT no implementado (clx run no expone --aot/--backend)`. No hay fallos.

```powershell
powershell -File examples\test\aot-parity\run-parity.ps1 -Backend both
```

| Backend | PASS | FAIL | SKIP | Exit |
|---|---:|---:|---:|---:|
| `wasm` | 116 | 0 | 1 | 0 |
| `aot` | 0 | 0 | 117 | 0 |

El exit global es 0 porque ningún backend produjo FAIL.

## Smoke de proyectos

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File examples\test\aot-parity\run-projects.ps1 -Json
```

**Resumen: 6 PASS, 3 FAIL, 4 SKIP (13 proyectos), exit code 1.**

| Proyecto | Resultado | Exit | Detalle |
|---|---|---:|---|
| `hello` | PASS | 0 | `Hello from CLS!` |
| `cmx-templates` | PASS | 0 | `OK: 16 paginas renderizadas` |
| `lang-features` | **FAIL** | 1 | Extensión nativa no encontrada (ver causa común). |
| `conformance` | **FAIL** | 1 | Extensión nativa no encontrada (ver causa común). |
| `brainfuck` | **FAIL** | 1 | Extensión nativa no encontrada (ver causa común). |
| `sqlite-orm` | PASS | 0 | `CHECK integrity=ok` (1.384 ms) |
| `pkgcheck` | PASS | 0 | `corrupt=` |
| `jit-examples/modules` | PASS | 0 | `cuadrado: 25` |
| `jit-examples/modules-isolation` | PASS | 0 | `pkg: 42 pkg` |
| `clsh` | SKIP | - | Requiere script `.sh` (`args[0]`). |
| `dns` | SKIP | - | Requiere `offline <vec.hex>...` o `live [host] [port]`. |
| `scheme` | SKIP | - | Requiere archivo `.scm` (`args[0]`). |
| `snake` | SKIP | - | Requiere archivo de replay (`args[0]`). |

### Causa común de los 3 FAIL (preexistente, no AOT)

Los tres proyectos declaran su librería nativa con un path relativo a la raíz
del repo (`examples/<proyecto>/.../x.dll`). El resolvedor actual de
`cls-jit::native_resolve` toma como raíz el directorio del proyecto (el ancestro
más cercano con `cls.json`) y concatena el path completo, duplicando el prefijo:

| Proyecto | Librería declarada | Path buscado (incorrecto) |
|---|---|---|
| `lang-features` | `examples/lang-features/ffi/langffi_shim.dll` | `examples/lang-features\examples/lang-features/ffi/langffi_shim.dll` |
| `conformance` | `examples/conformance/oracle/oracle.dll` | `examples/conformance\examples/conformance/oracle/oracle.dll` |
| `brainfuck` | `examples/brainfuck/oracle/bf.dll` | `examples/brainfuck\examples/brainfuck/oracle/bf.dll` |

Es un problema de resolución de paths nativos ajeno a este arnés y a AOT; no se
modificó ningún proyecto ni código de `cls-core`/`cls-jit`. Los `run.ps1`
propios de esos ejemplos usan el mismo path declarado, por lo que quedan
bloqueados por la misma causa. Se reporta como FAIL real, no se oculta con un
SKIP.

## Artefactos

- `results.json` - 117 resultados wasm del baseline.
- `projects-results.json` - 13 resultados del smoke de proyectos (incluye
  stdout/stderr completos y causa de cada FAIL).

## Limitaciones de la medición

- `b7` depende de `httpbin.org`; si no hay red, el arnés lo marca SKIP (no FAIL).
- Los tests/proyectos FFI dependen de Windows y de las DLLs versionadas en el
  repo.
- `pkgcheck` hashea 1 MB en CLS puro; aquí tardó 419 ms (caché caliente).
- `run-projects.ps1` valida exit + marcador de éxito, no el golden completo de
  cada proyecto (eso lo hacen los `run.ps1` propios).
- AOT no se ejecutó porque el CLI todavía no lo implementa.
