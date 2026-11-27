# cls-cir

Representación intermedia tipada de CLS (CIR) para el backend AOT. **No depende
de LLVM, inkwell ni wasmtime**: se construye y valida en cualquier build
portable.

## Pipeline

```text
AST aplanado + TypeMap
        │
        ▼  cls_cir::lower_module
CIR (funciones, locales, bloques, instrucciones, terminadores)
        │
        ▼  cls_cir::validate
CIR verificado (CFG + dominancia + tipos)
        │
        ▼  cls-backend-aot-stack (feature inkwell)
LLVM IR → objeto nativo
```

## Diseño

- **Funciones** con parámetros tipados, locales mutables y bloques básicos.
- **Instrucciones de tres direcciones** (`ValueId`) con `Span` de origen:
  `Param`, `Const`, `LocalGet`/`LocalSet`, `Bin`, `Cmp`, `Un`, `Cast`, `Call`.
- **Terminadores** explícitos: `Return`, `Jump`, `Branch`, `Unreachable`.
- **Locales mutables** en vez de PHIs: el lowering inicial guarda resultados de
  ramas en locales; LLVM los promueve con `mem2reg`/optimizaciones.
- **Verificador** (`validate`):
  - terminadores y targets de CFG;
  - alcanzabilidad desde el entry;
  - dominancia de los valores usados;
  - tipos de operandos, locales, comparaciones, casts y retornos;
  - aridad y firmas de llamadas (funciones y externs).

## Tipos

| CIR | ABI | Notas |
|---|---|---|
| `Int` | `i64` | Aritmética wrapping; división/resto con chequeo de cero |
| `Float` | `f64` | IEEE-754 |
| `Bool` | `i32` 0/1 | Condiciones se convierten con `!= 0` |
| `Char` | `i32` | Byte 0..255, no codepoint |
| `Void` | — | Sólo retorno |

## Uso

```rust
use cls_cir::{lower_module, validate, LowerOptions};

let cir = lower_module(&ast, &type_map, &target, &LowerOptions::default())?;
validate(&cir)?;
```

`LowerOptions::require_main` exige `function main(args: String[]) -> int`
(firma ABI del JIT). El parámetro `args` es un `i64` opaco en F2: leerlo da un
error accionable hasta que F4a implemente strings/arrays.

## Cobertura F2

Soportado: escalares, locales, `if`/`elif`/`else`, `while`, `loop`, `for`,
`switch`, `with`, `when`, operadores aritméticos/comparación/lógicos/bit a bit,
asignaciones, `++`/`--`, ternario, `if`-expresión con `* <-`, llamadas directas,
recursión, `print` y conversiones `int()`/`float()`/`bool()`.

Fuera de F2 (error con span): strings, arrays, records, tuplas, clases, enums,
`match`, closures, FFI, excepciones, `for each`, CMX y globals mutables.
