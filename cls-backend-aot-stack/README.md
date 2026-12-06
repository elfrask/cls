# cls-backend-aot-stack

Backend AOT nativo de CLS sobre LLVM. **Estado F3: subset escalar ejecutable**.
Con `--features inkwell`, `BackendCompile::compile` baja `AST -> CIR -> LLVM IR ->
objeto` y soporta `Object`, `LlvmIr`, `Bitcode`, `Assembly` y `Executable`
(objeto + `cls-aot-runtime` enlazado con `clang`). Sin la feature el build es
portable y `compile` devuelve un error accionable (no enlaza LLVM).

## Contenido

| Archivo | Rol |
| --- | --- |
| `src/lib.rs` | `AotStackCompile`, `AotStatus`, implementación de `BackendCompile` |
| `src/codegen.rs` | CIR -> LLVM IR -> objeto/IR/bitcode/assembly con inkwell |
| `src/link.rs` | Link driver: objeto + `cls-aot-runtime` -> ejecutable |
| `src/llvm_target_wrappers.c` | Wrappers de `LLVMInitializeAll*` para enlazar LLVM-C |
| `build.rs` | Detección del SDK y enlace dinámico contra `LLVM-C` |
| `tests/clang_object.rs` | Spike: LLVM IR -> objeto nativo con `clang` (sin inkwell) |
| `tests/inkwell_spike.rs` | Spike de inkwell (`--features inkwell`) |
| `tests/f2_scalar.rs` | 37 programas escalares + determinismo + `llvm-readobj` |
| `tests/support/programs.rs` | Programas compartidos F2/F3 + stdout/exit esperados |
| `tests/f3_execute.rs` | 44 programas ejecutados nativos + traps + arranque |
| `examples/emit_object.rs` | Compila un `.clsx` a `.obj`/`.ll`/`.bc`/`.s`/`.exe` |
| `examples/aot_probe.rs` | Imprime `AotStackCompile::for_host().status()` |

## F2/F3: qué compila

- tipos `Int`, `Float`, `Bool`, `Char`;
- locales `var`/`const`, `if`/`elif`/`else`, `while`, `loop`, `for`, `switch`,
  `with`, `when`, `return`/`break`/`continue`;
- aritmética, comparaciones, lógica short-circuit, bit a bit, shifts,
  asignaciones compuestas, `++`/`--`;
- ternario legacy, `?:` e `if`-expresión con `* <-`;
- llamadas directas, recursión, `print` y conversiones `int()`, `float()`,
  `bool()`.

`main` mantiene la firma ABI del JIT `(args: String[]) -> int`; el handle de
`args` viaja como `i64` opaco y leerlo es un error hasta F4a (strings/arrays).

Los objetos referencian los símbolos de `cls-aot-runtime`:
`cls_rt_print_i64`, `cls_rt_print_f64`, `cls_rt_print_bool`,
`cls_rt_print_char`, `cls_rt_print_end`, `cls_rt_panic_div_zero`,
`cls_rt_panic_div_overflow`, `cls_rt_pow_i64`, `cls_rt_pow_f64`.

En un ejecutable, el `main` CLS se emite como `cls_entry` (el símbolo `main` lo
define la CRT) y el runtime lo llama con la misma ABI `i64 (i64)`.

## Salidas

```rust
use cls_backend_api::OutputKind;

options.common.output = OutputKind::Object;     // .o/.obj (COFF/ELF/Mach-O)
options.common.output = OutputKind::LlvmIr;     // objeto + IR de texto
options.common.output = OutputKind::Bitcode;    // objeto + bitcode LLVM
options.common.output = OutputKind::Assembly;   // objeto + ensamblador
options.common.output = OutputKind::Executable; // objeto + runtime -> exe
```

Para `Executable`, `NativeArtifact::executable` trae los bytes del binario ya
enlazado. El link driver elige `clang` (toolchain LLVM, `AotOptions::linker` o
`PATH`) y el runtime (`AotOptions::runtime_lib`, `CLS_AOT_RUNTIME_LIB`, junto al
ejecutable o `target/{debug,release}`).

## Toolchain vs SDK

`cls-toolchain` distingue dos cosas:

* **toolchain**: `clang`, `lld-link`, etc. Alcanza para el spike de IR -> objeto.
* **SDK**: `llvm-config`, headers C++/C y `LLVM-C.lib`/`LLVM-C.dll`. Es lo que
  necesitan `llvm-sys`/inkwell.

En esta máquina `C:\Program Files\LLVM` es un toolchain (clang 23.1.4) pero no
un SDK. `clx setup llvm --install` instaló LLVM 23.1.6 completo en
`~/.cls/toolchains/llvm-23.1.6`; el probe prefiere ese SDK sobre `Program Files`.

## Compilar y testear

```powershell
# Build por defecto: no requiere LLVM ni compila inkwell.
cargo test -p cls-backend-aot-stack

# F2/F3: requieren el SDK gestionado. build.rs copia LLVM-C.dll a
# target/debug[/deps], así que no hace falta tocar el PATH en Windows.
cargo build -p cls-aot-runtime
cargo test -p cls-backend-aot-stack --features inkwell

cargo run -p cls-backend-aot-stack --example aot_probe

# Emitir un objeto/IR/bitcode/asm/ejecutable desde un .clsx.
cargo run -p cls-backend-aot-stack --features inkwell --example emit_object -- \
  programa.clsx --emit exe -o programa
```

`build.rs` busca el SDK en `LLVM_SYS_231_PREFIX`, `LLVM_HOME`, `LLVM_PREFIX`,
`~/.cls/toolchains/llvm-*` y `C:\Program Files\LLVM` (en ese orden de
preferencia por SDK completo). No hace falta exportar `LLVM_SYS_231_PREFIX` si
el SDK está en `~/.cls/toolchains`.

El test `clang_compiles_minimal_llvm_ir_to_a_native_object` imprime el comando
exacto, el tamaño y el magic del objeto. Si no hay `clang`, hace `eprintln!` y
termina OK (skip).

## inkwell en Windows

El SDK oficial 23.1.6 tiene dos problemas de empaquetado:

1. `llvm-config --system-libs` emite rutas de la máquina de build
   (`S:/llvm/.../zstd_static.lib`) y libs `zs.lib`/`xml2s.lib` que no existen.
2. Sus libs estáticas usan `rpmalloc` y chocan con el CRT de Rust.

Solución implementada:

- `llvm-sys` corre con `no-llvm-linking` + `disable-alltargets-init`.
- `build.rs` compila los 10 wrappers de `LLVMInitializeAll*` con `cc`.
- Se enlaza dinámicamente `LLVM-C.lib` (`LLVM-C.dll` en runtime).
- No se enlazan las libs estáticas de LLVM, zlib ni zstd.

En Linux/macOS se busca `libLLVM-C.so`/`libLLVM-C.dylib` o `libLLVM*.so`; si la
API C vive dentro de `libLLVM`, se enlaza esa.

## Fases

| Fase | Entregable | Duración relativa | Gate |
|---|---|---|---|
| F0 | Baseline, ADR, spike LLVM, CI mínimo | 1-2 semanas | `return 42` + `print` nativo en Win/Linux/macOS |
| F1 | API `BackendCompile`, crates, feature flags, extracción de pipeline/host | 2-3 semanas | `cargo test` verde; portable sin LLVM |
| F2 | CIR + verificación + emisión de objetos (subset escalar) | 3 semanas | **Completado**: 37 programas emiten `.o` válido y determinista |
| F3 | Runtime nativo + link + ejecución escalar | 4 semanas | **Completado**: 44 programas corren nativos; traps y arranque medidos |
| F4a | Arena, strings, arrays, records, tuples, internals nativos | 4-6 semanas | 70-80% de `units/`; 21 tests de internals |
| F4b | FFI estructurado + CMX | 2-3 semanas | Suites FFI/CMX 100% |
| F4c | Clases, enums, magics, closures, excepciones | 3-4 semanas | Corpus restante 100% |
| F5 | Paridad total, sandbox, performance, hardening | 2-3 semanas | 92/92 + 24/25 + diferenciales; 0 P0/P1 |
| F6 | Release, firma, rollback | 1-2 semanas | Artefactos firmados; portable intacto |
