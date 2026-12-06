# Matriz de features CLS → AOT

> **Estado F3 (implementado):** las features escalares marcadas F2 en tipos,
> expresiones y statements tienen lowering a CIR, emisión de objeto y
> **ejecución nativa** (Int/Float/Bool/Char, control de flujo, llamadas
> directas, recursión y `print`). El runtime expone `cls_rt_*`, el link usa
> `clang` y `clx run/build --backend aot` produce binarios. Strings, arrays,
> records, clases, enums, `match`, closures, FFI, excepciones, `for each` y CMX
> siguen en sus fases (F4a/F4b/F4c) y el lowering las rechaza con span.

Leyenda de dificultad:

- **Baja:** lowering directo con tipos/runtime existentes.
- **Media:** requiere ABI, layout o helper de runtime acotado.
- **Alta:** cross-cutting (EH, closures, FFI, dispatch dinámico, tags).
- **Bloqueante:** no se puede igualar sin cambiar lenguaje/frontend/representación.
- **N/A:** no implementado hoy en ningún backend.

## 1. Tipos

| Feature | WASM hoy | AOT | Fase | Notas |
|---|---|---|---|---|
| `Int`/`int`/`i64` | `i64` | Baja | F2 | Aritmética wrapping WASM; LLVM debe replicar |
| `Float`/`float`/`f64` | `f64` | Baja | F2 | IEEE-754 |
| `Bool` | `i32` 0/1 | Baja | F2 | — |
| `Char` | `i32`, byte 0..255 | Baja | F2 | No es codepoint |
| `String`/`str` | `(ptr<<32)\|len` | Media | F4a | Requiere arena baja; byte-based |
| `Null` | `0`/sentinel | Baja | F2 | Sentinel `i64::MIN` en `__next` |
| `Void`/`Empty` | sin valor | Baja | F2 | — |
| `Unknown` | error estricto | Baja | F2 | Typeck lo rechaza |
| `Value` | `i64` dinámico sin tag | Alta | F4a/F4b | Gap de `Value` local; tags de record |
| `JSON` | `Value`/record/array | Alta | F4a | `serde_json` en desktop |
| `Cmx` | ptr a 48 B | Media | F4b | Layout y `__intr_cmx_fmt` |
| `Callable` | handle tag-bit | Media/Alta | F4c | Tabla de funciones + closures |
| `i8..i32`, `f32` | `i64`/`f64` | Baja/Media | F2 | Anchos C en `structure`/FFI |
| `Array<T>` | `[cap][len][elems]` | Media | F4a | Bump/realloc/forward |
| `Tuple` | igual array, sin tag | Media | F4a | Índice dinámico heterogéneo es gap |
| `Record<K,V>` | hashmap `[cap][len][(k,v,tag)*24]` | Media | F4a | Runtime records |
| `Shape`/`interface` | compile-time | Baja | F2 | No genera código |
| Intersección `A & B` | compile-time | Baja | F2 | — |
| Unión de literales | comparación de valor | Baja | F2/F4c | Sin boxeo |
| Unión de primitivas | `[tag][valor]` | Media | F4a | Tags runtime |
| Unión nominal (clases/structs) | id runtime | Alta | F4c | `class_id`/`def_id` |
| `alias`/literal types | compile-time | Baja | F2 | — |
| Tipos función `(A)->B` | handle | Media | F4c | Tabla |
| Genéricos | borrado a `i64` | Media | F4c | Type map; coerción de frontera |
| Phantom `!T` | `i64` | Baja | F2 | No participa |
| Tipos C FFI | `ty_code` | Media | F4b | Layouts C |
| `Any` | eliminado | Baja | F2 | Typeck lo rechaza |

## 2. Expresiones

| Feature | AOT | Fase | Notas |
|---|---|---|---|
| Literales int/float/string/bool/null | Baja | F2 | Pool de strings |
| Identificador local/global | Baja | F2 | — |
| `ns::miembro` | Baja | F2 | Flatten |
| Aritmética `+ - * / % **` | Baja/Media | F2 | Div/0 check; pow runtime |
| `+` String | Baja | F4a | Runtime strings |
| Comparaciones | Media | F2/F4a | Strings por contenido; magics |
| Lógicos/bit a bit | Baja | F2 | Semántica shift LLVM |
| `is` builtin | Media | F4a | Tags |
| `is` clase/struct/enum | Media | F4c | IDs + narrowing |
| `in` | Media | F4a | Runtime + magics |
| Unarios `- ! ~` | Baja | F2 | Magics |
| `++`/`--` | Baja | F2 | Writeback |
| Asignación/compuestas | Baja/Media | F2/F4a | `%=` float no soportado |
| Ternario/legacy if-expr | Baja | F2 | — |
| `if`-expresión `* <-` | Baja/Media | F2 | Block resultado |
| `match` 4 modos | Media/Alta | F4a/F4c | Se baja a CIR |
| Llamada directa/defaults | Baja | F2 | Defaults expandidos |
| Type args explícitos | Baja | F2 | Typeck |
| `Clase.metodo()` static | Baja | F4c | Call directo |
| Constructor clase/struct | Media | F4a/F4c | Alloc + ctor |
| Función como valor | Alta | F4c | Handle/tabla |
| Objeto `__call` | Media | F4c | Vtable |
| Método de clase | Media | F4c | Vtable |
| Campo de clase | Media | F4c | Offset |
| Record/shape member | Media | F4a | Hash lookup |
| CMX member | Media | F4b | Offsets 0..40 |
| Miembro sobre unión | Alta | F4c | Dispatch por id |
| `Value`/JSON dinámico | Alta | F4a/F4b | Host calls |
| Index array/tuple/string | Media | F4a | Bounds check |
| `obj[i]` `__get`/`__set` | Media | F4c | Vtable |
| Literales array/tuple/record | Media | F4a | Alloc |
| Spread array/record/props | Media | F4a/F4b | Runtime |
| Arrow functions | Alta | F4c | Capturas |
| Interpolación | Baja | F4a | Runtime strings |
| Literal CMX | Media | F4b | 48 B |
| `await` | N/A | — | Emisor no lo compila |
| Spread/rest en llamadas | N/A | — | No implementado |
| `module`/`namespace` valor | N/A | — | Gap |

## 3. Statements

| Feature | AOT | Fase | Notas |
|---|---|---|---|
| `var`/`let`/`const` | Baja | F2 | Locals |
| `function`/`method`/`static` | Baja | F2/F4c | `async` N/A |
| `if`/`elif`/`else` | Baja | F2 | — |
| `while`/`loop`/`for` | Baja | F2 | — |
| `for each` | Media | F4a/F4c | Arrays/tuplas/enums/magic |
| `switch`/`case` | Baja | F2 | If-chain |
| `try/catch/finally` | Alta | F4c | EH |
| `with x in` | Baja | F2 | Passthrough |
| `return`/`break`/`continue` | Baja | F2 | Dead-flow |
| `* <-`/`match <-` | Media | F2/F4a | Block resultado |
| Clases/structs/interfaces/alias/enums | Baja/Media | F4c | Metadatos |
| `module`/`namespace` | N/A | — | Gap |
| Destructuring enum/clase | Media | F4c | Payload/magics |
| Imports/exports | Baja | F1 | Flatten |
| `when` | Baja | F1 | Requiere target correcto en typeck |
| `#config`/`@meta` | N/A | — | No implementado |
| Bloques/scopes | Baja | F2 | Shadowing |

## 4. OOP

| Feature | AOT | Fase | Notas |
|---|---|---|---|
| Clase + ctor | Media | F4c | Alloc + vtable + class_id |
| Campos con inicializador | Media | F4c | JIT zero-inicializa; mantener paridad |
| Métodos/herencia simple | Media | F4c | Vtable/ancestros |
| `implements` | Baja | F2 | Typeck |
| `super` | Media | F4c | Call/offset |
| `me` | Baja | F4c | Param 0 |
| Static fields/methods | Baja | F4c | Globals/call directo |
| Visibilidad/readonly | Baja | F2/F4c | Compile-time |
| Upcast | Baja/Media | F4c | Ancestros |
| `is` clase/struct/enum | Media | F4c | IDs |
| Magic methods (24) | Media | F4c | Vtable |
| `__match`/`__unpack` | Media | F4c | Vtable + enum |
| `__destructurate` | Media | F4c | Vtable |
| `print` de clase | Media | F4c | `__repr`/`__toString` |
| `structure` | Media | F4a | Layout C |
| Layout C ABI | Media | F4a/F4b | Header 16 B + data |
| Arrays inline `T[n]` | Baja | F4a | Solo layout |
| Interfaces | Baja | F2 | Typeck |
| Enum unit-only | Baja | F4c | `(def_id<<32)\|idx` |
| Enum con payload | Media | F4c | Heap |
| Enum en módulos | Media | F1/F4c | Flatten |
| Clase genérica | Media | F4c | Gap retorno `T` |

## 5. Genéricos

| Feature | AOT | Fase | Notas |
|---|---|---|---|
| `id<T>(x:T)->T` | Media | F4c | Borrado a i64 |
| Type args explícitos | Baja | F2 | Typeck |
| Inferencia de shapes anidadas | Baja | F2 | Typeck |
| Defaults `<T=Int>` | Baja | F2 | Typeck |
| Phantom `!T` | Baja | F2 | — |
| Clases genéricas | Media | F4c | Gap retorno `T` |
| Interfaces genéricas + `T["k"]` | Baja | F2 | Typeck |
| Unión con type param | Media | F4c | Tag de record |

## 6. Closures y function values

| Feature | AOT | Fase | Notas |
|---|---|---|---|
| Arrow expresión/bloque/sin args | Media | F4c | Función sintética |
| `=>` alias | Baja | F4c | — |
| Captura por referencia | Alta | F4c | Promoción a heap |
| Captura por iteración | Alta | F4c | Slot por iteración |
| Función como valor | Alta | F4c | Handle/tabla |
| `Callable` | Media | F4c | Handle |
| `is Callable` | Alta | F4c | `v>>32==0` |
| Llamada indirecta tipada | Alta | F4c | Firma uniforme |
| `Array.map` | Media | F4c | Loop + indirect |
| `CMX.tagCallable`/`tryCallTag` | Media | F4b/F4c | Handle + indirect |
| `print(fn)` | Baja | F4c | Runtime |
| Rest/spread | N/A | — | No implementado |

## 7. CMX

| Feature | AOT | Fase | Notas |
|---|---|---|---|
| Elemento/self-closing | Media | F4b | 48 B |
| Atributos string/expr/shorthand/bare | Media | F4b | Record props |
| Spread props | Media | F4b | Merge |
| Children expresión/array | Media | F4b | Stride 16 |
| `kind` 0/1 | Baja | F4b | Offset 24 |
| Componente (tag mayúscula) | Media | F4b/F4c | `tagCallable` |
| Clase core `CMX` | Media | F4b | Métodos |
| `print(cmx)` | Media | F4b | `__intr_cmx_fmt` |
| `is Cmx` | Baja | F4b | Typeck |
| `Cmx -> String` | Baja | F4b | Offset 0 |
| Render HTML | Baja | F4b | Userland |

## 8. Módulos e imports

| Feature | AOT | Fase | Notas |
|---|---|---|---|
| `import`/`from`/`export` | Baja | F1 | Flatten |
| `export {}` con rename/namespace | Baja | F1 | Flatten |
| Barrel/re-export | Baja | F1 | Flatten |
| Dedupe/spans `100000*n` | Baja | F1 | Driver |
| `cls.json`/`pathModules` | Baja | F1 | Resolver |
| Internos `math`/`json`/`fs`/`http`/`strings` | Media | F4a/F4b | Host |
| `module`/`namespace` | N/A | — | Gap |
| `.clslib`/`Lib.load` | N/A | — | Stub |
| FFI en módulos | Media | F4b | Flatten |
| `export function` embedding | Media | F1/F5 | `clx:exports`/metadata |

## 9. FFI

| Feature | AOT | Fase | Notas |
|---|---|---|---|
| `extension "lib" as C` | Alta | F4b | Import host o llamada directa |
| Tipos C escalares | Media | F4b | `ty_code` |
| `CString` | Media | F4b | Copia NUL |
| `CPtr` | Media | F4b | Puntero crudo |
| `CStruct`/`Struct(n)` | Alta | F4b | `base+16` |
| `CRecord`/`CArray` | Alta | F4b | Layouts; zero-copy con arena |
| Estructuras nativas | Media | F4b | Layout C |
| Variables nativas | Media | F4b | get/set |
| `when(os:) + extension` | Baja/Media | F1/F4b | Target |
| Aridad ≤16 | Baja | F4b | libffi |
| Callbacks C→CLS | Bloqueante | — | No implementado; futuro `CFunc` |
| Kinds no-C | N/A | — | Solo C |

## 10. Errores, match y control

| Feature | AOT | Fase | Notas |
|---|---|---|---|
| `throw(msg)` | Media | F4c | Payload `(msg, span)` |
| `try/catch/finally` | Alta | F4c | setjmp/longjmp desktop |
| Múltiples catch tipados | Bloqueante | — | El emisor usa solo el primero |
| `catch (e: Tipo)` | Bloqueante | — | Tipo ignorado hoy |
| Errores runtime (div0, OOB) | Media | F3/F4a | Excepción o trap |
| Trace no capturado | Alta | F4c/F5 | Shadow stack + fuente |
| Shadow call stack | Media | F3/F4c | 12 B/frame |
| wasmtime vs wasmi | N/A | — | AOT tiene su propio modo |
| Typeck estricto | Baja | F1 | Compartido |
| `match` valor/patrón/tipo/cond | Media/Alta | F4a/F4c | Bajar a CIR |
| `switch` | Baja | F2 | — |
| `when` | Baja | F1 | Target correcto |

## 11. Contenedores y conversiones

| Feature | AOT | Fase | Notas |
|---|---|---|---|
| `upper/lower/trim/contains/...` | Media | F4a | Runtime strings |
| `slice/split/indexOf/length` | Media | F4a | Bytes |
| `s[i]` | Media | F4a | String de 1 byte |
| `toChar`/`toBytes` | Media | F4a | Strides 4/8 |
| `char(n)`/`ord(c)` | Baja | F2 | — |
| `push/pop/shift/unshift/reverse` | Media | F4a | Realloc + writeback |
| `indexOf/includes/join/map` | Media | F4a/F4c | Runtime |
| Array length/literal/spread | Media | F4a | Layout |
| Tuple index/length/join/foreach | Media | F4a | — |
| Record get/set/keys/values/has | Media | F4a | Hash |
| Record spread | Media | F4a | Merge |
| `print`/`str` compuestos | Media | F4a | Formato |
| Valores compuestos en records | Media | F4a | Tag 9 raw string |
| Interpolación | Baja | F4a | Runtime |
| `int/float/str/bool/type/len` | Media | F4a | Runtime |
| `Int->Float` | Baja | F2 | Única coerción implícita |
| `toString/str` | Media | F4a | Magics |
| `input/now/sleep/exit` | Media | F3 | Host |

## 12. Value/JSON y sandbox

| Feature | AOT | Fase | Notas |
|---|---|---|---|
| `Value` param/retorno | Alta | F4a | i64; sin tag de primitivo |
| `Value` local | Bloqueante | — | Gap actual |
| Unión taggeada | Media | F4a | `[tag][valor]` |
| Tags de record | Media | F4a | 0..9 |
| `json.parse` | Alta | F4a | serde_json desktop |
| `json.stringify` | Alta | F4a | Tags/magics |
| AnyMember/AnyIndex | Alta | F4a | Host |
| `match is` sobre `Value` | Baja | F4a | Rechazado por typeck |
| `memoryLimit` | Media | F5 | Cap de arena |
| `maxExecutionTime` | Alta | F5 | Watchdog/safepoints |
| `maxOutputBytes`/`maxFileSize` | Media | F5 | Runtime |
| `sandbox.allow*` | Baja/Media | F5 | Host |
| `config()` | Media | F5 | Record |
| GC | Baja (paridad) | — | Bump sin free; futuro |
| String pool | Media | F4a | Blob + tabla |
| `memory.grow` | Media | F4a | Arena grow/cap |

## 13. Top 10 riesgos

1. **ABI de punteros empaquetados de 32 bits** (`(ptr<<32)|len`, handles, enums). Romperlo rompe todo. Mitigación: arena baja de 2 GiB / offsets.
2. **Excepciones, `finally` y trace**. `setjmp/longjmp` + pase de salidas; pruebas de spans/frames.
3. **Closures y function values**. Tabla de funciones, capturas por referencia, tag-bit.
4. **Genéricos borrados y type map**. CIR debe resolver coerciones; no dejar `T` al backend.
5. **CMX y uniones taggeadas**. Layouts exactos, tags runtime, `__intr_cmx_fmt`.
6. **FFI estructurada**. `CStruct` en `base+16`, `CRecord`/`CArray`, buffers externos.
7. **Internals wasm32-only**. Port nativo con `cfg`, `__cls_alloc`, `no_std`.
8. **Spans sin file_id**. SourceMap con `100000*n`; `SourceId` futuro.
9. **Target/`when` incorrecto**. Typeck debe usar el target de codegen, no el host.
10. **Sandbox nativo**. AOT no tiene la arena/tiempo de wasmtime; modelo de confianza explícito.

## 14. Features bloqueantes o fuera de v1

- Múltiples `catch` tipados (el emisor usa el primero).
- `Value` local con tag (gap actual).
- Índice dinámico de tupla heterogénea (gap actual).
- `module`/`namespace` como valor (gap).
- Callbacks C→CLS (no implementado).
- Rest params/spread en llamadas (no implementado).
- `async/await` (no implementado).
- `macro`/`global`/`sync`, `#config`, `@meta` (no implementados).
- `.clslib`/`Lib.load` (stub).
- Kinds de `extension` no-C.
- AVR en v1 (punteros 16-bit incompatibles con packed; LLVM experimental).

Estas features no bloquean el AOT de v1; se documentan como paridad pendiente o fuera de alcance.

## 15. Mapeo a fases

| Fase | Features |
|---|---|
| F2 | Escalares, control de flujo, llamadas directas, `print`, aliases/interfaces, `when`, módulos |
| F4a | Strings, arrays, records, tuples, uniones de primitivas, Value/JSON básico, internals |
| F4b | FFI, CMX, spread props, estructuras |
| F4c | Clases, enums, magics, closures, function values, EH, match avanzado |
| F5 | Sandbox, límites, performance, paridad total, features de borde |
| Post-v1 | Callbacks C→CLS, `Value` local, múltiples catch, MCU/AVR |
