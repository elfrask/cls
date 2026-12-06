# Runtime nativo, memoria, FFI y LLVM

## 1. Modelo de memoria

### 1.1 Restricción fundacional: `ptr < 2^31`

CLS representa strings como `(ptr << 32) | len` y los lee con shift aritmético:

```rust
let ptr = (packed >> 32) as usize;
```

Si `ptr` tiene el bit 31 en 1, `ptr as i64 << 32` pone el bit 63 y `>> 32` sign-extiende; el puntero resultante es inválido. Además `ptr == 0` significa string vacío. Por lo tanto, **toda la arena que contenga strings debe vivir en `[1, 2^31)`**. No es un límite de 4 GiB sino de 2 GiB.

### 1.2 `Arena32Absolute` (default desktop v1)

- Reservar VA baja (<2 GiB) con `mmap(MAP_32BIT)`/`VirtualAlloc` y commit-on-demand.
- Bump allocator de 8 bytes, mismo layout que el JIT.
- **Punteros absolutos**, no offsets: `ptr` es una dirección válida del proceso.
- Se conservan byte a byte:
  - string `(ptr<<32)|len`;
  - array `[cap][len][elems]`;
  - record `[cap][len][(key,val,tag)*24]`;
  - struct `[def_id][n][data C]` con data en `+16`;
  - clase `[vtable_start][class_id][campos...]`;
  - enum unit `(def_id<<32)|idx`; enum payload `[def_id][idx][arity][slots]`;
  - CMX 48 B;
  - unión `[tag][valor]`;
  - handle de función `(idx<<1)` / closure `(ptr<<1)|1`.
- Ventajas:
  - `cls-internals` se reutiliza casi sin cambios;
  - FFI `CRecord`/`CArray`/`CStruct` es **zero-copy** (el puntero CLS ya es host);
  - no hay traducción offset↔host en el hot path.
- Costos:
  - reserva de 2 GiB de VA (no RAM);
  - sin `realloc`/grow de la arena: los punteros son crudos y quedarían colgados;
  - sin GC móvil;
  - la dirección 0 nunca es válida.

### 1.3 Fallback `Arena32Offset`

Si el SO no permite reservar bajo 2 GiB (ASLR, DLLs, macOS, Windows), se usa:

- arena en cualquier dirección;
- strings/objetos guardan **offsets u32**;
- acceso = `arena_base + offset`;
- FFI traduce offset↔host como hoy.

Es más lento y requiere traducción, pero mantiene la semántica. `AotOptions` debe permitir elegir `--mem-model=absolute|offset`; el default intenta absolute y cae a offset con warning.

### 1.4 `Mcu32`

- Arena estática en `.bss` (`static mut ARENA: [u8; N]`, alineada 8).
- Punteros de 32 bits; el packed sigue funcionando.
- Sin `mmap`, sin FFI, sin JSON, sin CMX en el perfil inicial.
- `Int` sigue siendo i64 y `Float` f64; en Cortex-M4F el f64 es soft-float y el código crece. Documentar.
- AVR queda fuera de v1: punteros de 16 bits incompatibles con el packed y LLVM AVR experimental.

### 1.5 Allocator y GC

- v1: bump allocator, sin free, sin GC. Es la paridad actual del JIT.
- `__cls_alloc(size: i64) -> i64`; `size <= 0` devuelve 0; 8-alineado; `+8` de slack como el JIT.
- OOM: `cls_rt_oom()`; con excepciones lanza `"memoria insuficiente"`, sin excepciones aborta con mensaje.
- No devolver 0 a internals: muchos sitios no chequean y escribirían en la dirección 0.
- GC futuro: mark-sweep preciso requeriría shadow stack/stack maps y write barriers; es un proyecto aparte.

### 1.6 String pool

- Los literales se concatenan en un blob en `.rodata` y se copian al inicio de la arena en `cls_rt_init`.
- La tabla `str_table` se parchea en runtime con `((base+off)<<32)|len`; `__load_str(idx)` es un solo load.
- No poner literales directamente en `.rodata` como packed: una PIE/PE puede mapearlos por encima de 2 GiB.

## 2. Runtime nativo (`cls-aot-runtime`)

### 2.1 Posicionamiento

`cls-aot-runtime` es una biblioteca de soporte para el código generado. No compila, no parsea, no resuelve módulos. Expone:

1. una ABI C `cls_rt_*` consumida por el objeto LLVM;
2. una API Rust para embeddings/nodos;
3. `no_std` en el núcleo y `std` en módulos desktop.

`cls-runtime` no se toca: sigue siendo la fachada de nodos (FFI, VFS, errores).

### 2.2 Módulos

```
cls-aot-runtime/
├── abi.rs        # ClsProgramInfo, ClsExport, ClsSourceFile, ClsHostVtable
├── arena.rs      # reserva <2GiB, bump, snapshot/restore, OOM
├── pool.rs       # blob -> arena, tabla packed
├── mem.rs        # reexport de internals::mem
├── ctx.rs        # RtCtx: impl HostCtx
├── exc.rs        # handler stack, setjmp/longjmp, throw/rethrow
├── shadow.rs     # frames 12 B, enter/exit/restore, overflow
├── fntab.rs      # fn table + vtables como arrays de punteros
├── entry.rs      # cls_rt_run, args, init_globals, exit code
├── diag.rs       # error report (std) / minimal (no_std)
├── capi.rs       # #[no_mangle] cls_rt_*
├── ffi/          # feature ffi: libloading + libffi, Cif cache
├── desktop/      # feature std: fs, http, os, path, process, time, random, json
└── embedded/     # hooks: output, clock, rng, panic, alloc-error
```

### 2.3 `ClsProgramInfo`

El compilador AOT emite en `.rodata`/`.data`:

```rust
#[repr(C)]
pub struct ClsProgramInfo {
    pub abi_version: u32,
    pub flags: u32,
    pub pool_blob: *const u8,
    pub pool_blob_len: usize,
    pub pool_count: u32,
    pub str_table: *mut i64,          // parcheada en init
    pub fn_table: *const ClsFn,
    pub fn_count: u32,
    pub vtables: *const ClsFn,
    pub vtable_count: u32,
    pub exports: *const ClsExport,
    pub export_count: u32,
    pub sources: *const ClsSourceFile,
    pub source_count: u32,
    pub entry: extern "C" fn(i64) -> i64,
    pub init_globals: Option<extern "C" fn()>,
    pub config: *const ClsConfigKV,
    pub config_count: u32,
}
```

`entry` mantiene la firma actual: `main(args_ptr: i64) -> i64`, donde `args_ptr` apunta a un `Array<String>`.

### 2.4 Entrypoint

```
cls_rt_run(program, argc, argv):
  1. arena_init
  2. pool_init
  3. shadow_init
  4. host_init(config)
  5. app_args = argv[1..]
  6. args_ptr = build_array_string(app_args)
  7. init_globals()
  8. instalar handler externo
  9. code = entry(args_ptr)
 10. si excepción no capturada: extraer (msg,span) + shadow, reportar, code=1
 11. shutdown; return code
```

`main` no lleva `__capturas`; el resto de funciones top-level sí. Mantener esa convención.

### 2.5 Host functions

- Reutilizar los cuerpos de `cls-jit/src/host.rs` extrayéndolos a `cls-runtime-host`.
- `env.*` en WASM se mapea a símbolos `cls_rt_*` en AOT.
- Núcleo portable: `print_*`, `now`, `sleep`, `exit`, `trap`, `input`, `any_to_bool`, `json_*`, `any_member`, `any_index`, `fn_handle`, `fn_to_string`, `host_call`, `config_record`.
- Desktop: `fs_*`, `http_*`, `os_*`, `path_*`, `process_*`, `time_*`, `random_*`.
- MCU: hooks (`write`, `now`, `sleep`, `random`) implementados por la board.

#### 2.5.1 Símbolos `cls_rt_*` implementados en F3

`cls-aot-runtime` implementa estas declaraciones externas con la **misma
semántica que el JIT**:

| Símbolo | Firma | Semántica |
|---|---|---|
| `cls_rt_print_i64` | `(i64) -> void` | Imprime el entero |
| `cls_rt_print_f64` | `(f64) -> void` | `Display` de Rust (igual que el JIT) |
| `cls_rt_print_bool` | `(i32) -> void` | Imprime `true`/`false` |
| `cls_rt_print_char` | `(i32) -> void` | Imprime el byte 0..255 (UTF-8 lossy) |
| `cls_rt_print_end` | `() -> void` | Termina la línea y resetea `first_in_line` |
| `cls_rt_panic_div_zero` | `(i64) -> !` | Trap de división por cero; `span=(line<<32)\|col`; no retorna |
| `cls_rt_panic_div_overflow` | `(i64) -> !` | Trap de `INT64_MIN / -1`; no retorna |
| `cls_rt_pow_i64` | `(i64, i64) -> i64` | `libm::pow` + cast saturante (igual que `__intr_pow_num`) |
| `cls_rt_pow_f64` | `(f64, f64) -> f64` | `libm::pow` |
| `cls_rt_exit` | `(i64) -> !` | Termina el proceso |
| `cls_rt_run` | `(fn(i64)->i64) -> i32` | Ejecuta el entry con args opacos |

`print_*` replica el formato del host WASM: **un espacio entre argumentos de una
misma llamada** y newline al final. No imprime el espacio inicial. F3 usa un
`AtomicBool` global (single-thread); el TLS/contexto por hilo llega con la API
de embeddings.

El chequeo de divisor cero y el de `INT64_MIN / -1` los inserta el lowering
antes de `sdiv`/`srem`. `INT64_MIN % -1` se resuelve a `0` sin ejecutar `srem`
(UB en LLVM). Los traps escriben a stderr `[Runtime Error] ... (line:col)` y
salen con código 1.

#### 2.5.2 Entrypoint y link (F3)

El codegen renombra el `main` CLS a `cls_entry` al emitir `OutputKind::Executable`
(el símbolo `main` lo define la CRT). El runtime define el `main` C, llama
`cls_entry(0)` y devuelve el código. En F4a el handle `0` se reemplaza por un
`Array<String>` real sin cambiar la firma.

El link driver usa `clang` (toolchain LLVM, `AotOptions::linker` o `PATH`) y
busca el runtime en `AotOptions::runtime_lib`, `CLS_AOT_RUNTIME_LIB`, junto al
ejecutable y en `target/{debug,release}`. En Windows agrega las DLL import libs
que necesita la staticlib de Rust (`ws2_32`, `synchronization`, `ntdll`,
`userenv`, `advapi32`, `bcrypt`, `dbghelp`); en Linux usa `-no-pie` y
`pthread/dl/m/rt/util/gcc_s`.

### 2.6 `cls-internals` nativo

`cls-internals/wasm` ya es `#![no_std]` y casi todo el código es portable. Cambios necesarios:

- `core::arch::wasm32::unreachable()` → `cfg(target_arch = "wasm32")`; en nativo `abort`/bucle.
- `#[panic_handler]` sólo en artefacto final, no en rlib.
- `#[global_allocator]` cfg-out en staticlib nativa; en desktop lo provee std; en MCU se define un arena allocator.
- `__cls_alloc` lo provee `cls-aot-runtime` con la misma firma `(i64)->i64`.
- `static mut __intr_parse_error` → TLS/contexto.
- `build.rs` no debe compilar el sub-crate wasm cuando se compila para un target nativo.
- `crate-type` agrega `rlib`/`staticlib`.
- `libm` se mantiene; `to_uppercase`/`format!`/`parse::<f64>` se feature-gatean para MCU.

## 3. Excepciones

### 3.1 Qué reproducir

- Tag con payload `(msg, span)`; `span = (line<<32)|col`.
- `catch` bindea `"Error de runtime: " + msg`.
- `finally` corre siempre.
- `return`/`break`/`continue` que cruzan un `finally` se difieren (`exit_kind`/`exit_val`).
- Errores de runtime (div0, OOB) son excepciones CLS en modo con excepciones; traps en modo sin excepciones.
- `throw` no capturado termina con reporte + shadow stack.

### 3.2 Decisión desktop v1: `setjmp/longjmp`

- `cls_rt_try_enter(&h)` hace `setjmp` y guarda `shadow_sp` + handler previo.
- `cls_rt_throw(msg, span)` guarda payload y `longjmp` al handler tope.
- El `catch` restaura `shadow_sp` y lee `cls_rt_exc_msg/span`.
- `cls_rt_rethrow` tras `finally`.
- El pase CIR `exits` baja `finally` y salidas abruptas; el backend no lo reimplementa.

Caveats:

- No debe haber frames Rust con destructores entre `setjmp` y `longjmp`; el código generado y `cls-rt` de EH son POD/`extern "C"`.
- `returns_twice` y variables volátiles: el código generado no debe confiar en SSA a través de `setjmp`; usar `alloca`/memoria.
- En Windows, `setjmp`/`longjmp` funcionan, pero no se mezclan con SEH.
- Stack overflow: guard de profundidad en prólogo; `cls_rt_stack_overflow()`.

### 3.3 Modo sin excepciones

- `exceptions=false`: `try/catch` es error de compilación; `throw` → `cls_rt_trap`.
- Es la paridad con wasmi y el modo MCU.
- Los errores de runtime conservan mensaje/span donde sea posible.

### 3.4 Futuro

- Itanium EH (`invoke`/`landingpad`) en Unix/macOS detrás de flag.
- Windows SEH (`catchswitch`/`catchpad`) no está expuesto por inkwell 0.11; requeriría `llvm-sys` raw. No en v1.
- No mezclar modelos en un mismo binario.

## 4. FFI

### 4.1 Estado actual

```
extension -> import env.<sym>__<sig>@<lib>
wasmtime host -> lee args de memoria lineal -> Value
NativeBackend -> libloading (dlopen/LoadLibrary) + libffi
Cif::new por llamada + Vec por llamada
```

El `Cif` por llamada es el mayor costo. La optimización aplica también al JIT.

### 4.2 AOT

- Reutilizar `cls-runtime/src/ffi.rs` (`NativeType`, `NativeBackend`, `NativeRet`) y `native_backend.rs`.
- Cachear `Cif` por firma `(ret, params)`.
- Para símbolos conocidos, emitir **llamada indirecta tipada**: slot de símbolo resuelto + prototipo LLVM exacto; sin libffi.
- libffi queda para firmas dinámicas/`Any`/layouts variables.
- `CString`: copiar + NUL.
- `CRecord`/`CArray`/`CStruct`: zero-copy con `Arena32Absolute`; range check para buffers externos.
- `CFloat` (f32) se puede soportar en AOT; hoy el dispatcher lo rechaza.
- Límite de 16 args; validar en typeck además del runtime.
- Variables nativas: get/set siguen siendo funciones; no acceso directo al símbolo.

### 4.3 Linkeo

- **Dinámico (default):** `cls_rt_ffi_resolve(lib, sym)` con `libloading`; respeta `when(os:)`, DLLs de usuario y `pathModulesNatives`.
- **Directo:** linkear contra `.lib`/`.a`; útil para MCU o binarios estáticos. Pierde elección runtime y DLLs no presentes en link-time.
- El nombre del símbolo debe sobrevivir al strip: la tabla de firmas es data.

### 4.4 Callbacks C→CLS

- No existen hoy. AOT puede agregar `CFunc(firma)` con un thunk `extern "C"` que:
  - carga el handle CLS,
  - llama `fn_table[handle>>1]` con `__capturas`,
  - convierte el retorno.
- Para APIs con `void* userdata`, el handle viaja en `userdata`; para APIs sin userdata (qsort), usar pila de slots.
- Un `throw` que cruce un frame C es UB; el thunk debe capturar y devolver error, y el caller CLS relanzar.
- Fuera de v1.

## 5. LLVM/inkwell

### 5.1 Versiones

Verificado en 2026-11:

- LLVM **23.1.6**
- `inkwell` **0.11.0** (feature `llvm23-1`)
- `llvm-sys` **231.0.2**

`inkwell 0.11` soporta LLVM 12–23. No existe feature `debug_info`; `inkwell::debug_info` está siempre disponible. Evitar `target-all` (default) si se quiere reducir build; usar `default-features = false`.

### 5.2 Windows

El paquete oficial de LLVM es un toolchain, no un SDK: no trae `llvm-config` ni las librerías estáticas que `llvm-sys` necesita. Opciones:

1. Compilar LLVM 23.1.6 desde fuente con MSVC + CMake + Ninja.
2. Usar un build no oficial verificado que incluya `llvm-config` y libs estáticas.
3. CI en Linux/WSL y cross-compilar Windows (más complejo para MSVC).

Requisitos:

- `LLVM_SYS_231_PREFIX` apuntando al prefijo de LLVM (opcional si el SDK está en
  `~/.cls/toolchains/llvm-*`; `build.rs` lo detecta).
- CRT consistente: `cls-aot` con `/MD`; LLVM con `CMAKE_MSVC_RUNTIME_LIBRARY=MultiThreadedDLL`.
- `cl.exe` desde “x64 Native Tools Command Prompt”; el `link.exe` de MSYS2 en `PATH` es una trampa.
- `lld-link` o `link.exe` con ruta absoluta.

**Workaround implementado para el SDK oficial 23.1.6**: sus libs estáticas
dependen de zstd/xml2 no empaquetados y usan `rpmalloc`, que choca con el CRT de
Rust. En vez de enlazar las libs estáticas:

- `llvm-sys` usa `no-llvm-linking` + `disable-alltargets-init`;
- `build.rs` compila los wrappers de `LLVMInitializeAll*` con `cc`;
- se enlaza dinámicamente `LLVM-C.lib` y en runtime se usa `LLVM-C.dll`;
- no se enlazan las libs estáticas de LLVM, zlib ni zstd.

Esto permite que `inkwell` cree, verifique e imprima IR con el SDK oficial, sin
depender de `llvm-config --system-libs`.

### 5.3 Linux/macOS

- Linux: `llvm-23-dev`, `clang-23`, `lld-23`; `LLVM_SYS_231_PREFIX=/usr/lib/llvm-23`.
- macOS: Homebrew `llvm@23`; `LLVM_SYS_231_PREFIX=$(brew --prefix llvm@23)`; Xcode CLT para `ld64`/`dsymutil`.
- En release, link estático de LLVM para no depender de `libLLVM-23.so`.

### 5.4 Targets

| CLS/CLI | Triple LLVM | CPU/features | Linker |
|---|---|---|---|
| `x86_64-windows-msvc` | `x86_64-pc-windows-msvc` | `x86-64` | `lld-link`/`link.exe` |
| `x86_64-linux-gnu` | `x86_64-unknown-linux-gnu` | `x86-64,+sse2` | `clang` + `ld.lld` |
| `x86_64-linux-musl` | `x86_64-unknown-linux-musl` | `x86-64,+sse2` | `clang` + `ld.lld` static |
| `aarch64-linux-gnu` | `aarch64-unknown-linux-gnu` | `generic,+neon` | `clang` + `ld.lld` |
| `aarch64-macos` | `arm64-apple-darwin` | `apple-m1`/`generic,+neon` | `clang` + `ld64` |
| `aarch64-windows-msvc` | `aarch64-pc-windows-msvc` | `generic,+neon` | `lld-link` |
| `thumbv7em-none-eabihf` | `thumbv7em-none-eabihf` | `cortex-m4`/`m7` | `rust-lld`/`ld.lld` |
| `riscv32imac-unknown-none-elf` | `riscv32-unknown-elf` | `generic-rv32,+m,+a,+c`, ABI `ilp32` | `rust-lld`/`ld.lld` |
| `avr-none` | `avr-unknown-unknown` | `atmega328p` | `avr-ld` (fuera de v1) |

El data layout se toma de `TargetMachine::get_target_data().get_data_layout()`; nunca hardcodear.

### 5.5 Emisión de objeto

```rust
Target::initialize_x86(&InitializationConfig::default())?;
let triple = TargetTriple::create("x86_64-pc-windows-msvc");
let target = Target::from_triple(&triple)?;
let options = TargetMachineOptions::new()
    .set_cpu("x86-64")
    .set_features("")
    .set_level(OptimizationLevel::Default)
    .set_reloc_mode(RelocMode::Default)
    .set_code_model(CodeModel::Small);
let tm = target.create_target_machine_from_options(&triple, options)
    .ok_or(AotError::TargetMachine)?;

module.set_triple(&triple);
module.set_data_layout(&tm.get_target_data().get_data_layout());

// ... emitir IR + debug ...

module.verify().map_err(AotError::Verify)?;
module.run_passes("default<O2>", &tm, PassBuilderOptions::create())?;
tm.write_to_file(&module, FileType::Object, Path::new("app.o"))?;
```

`ObjectFile` de inkwell es un lector, no el emisor. Para objeto se usa `TargetMachine` + `FileType::Object`.

### 5.6 Debug info

- `DICompileUnit` por programa; `DIFile` por módulo; `DINamespace` por módulo.
- `DISubprogram` por función/método/closure; `linkage_name` manglado, `name` CLS, `scope_line`, flags.
- `DILocation` por sentencia/expresión/llamada/throw/catch; `set_current_debug_location`.
- `DILocalVariable`/`DIParameter`; `insert_declare_at_end`; `insert_dbg_value_before` en asignaciones.
- `DILexicalBlock` por scope.
- `DIBasicType`, `DICompositeType` (struct/class/array/union/enum), `DIDerivedType` (punteros/typedefs), `DIEnumerator`.
- `DWARFSourceLanguage::C` (lo que mejor parsean gdb/lldb/VS); `DW_AT_producer = "cls 2.0.0 (LLVM 23.1.6)"`.
- `DWARFEmissionKind::Full` / `LineTablesOnly` / `None`.
- Windows: CodeView + PDB; **no** emitir DWARF y CodeView a la vez en COFF.
- `finalize()` antes de `verify()` y de emitir.
- Pretty-printers: GDB/LLDB Python + Natvis para `ClsString`, `ClsArray`, `ClsRecord`, `ClsObject`, `ClsCmx`, `ClsValue`.

Mapeo de spans:

```rust
fn debug_loc(span: &Span) -> (u32, u32, u32) {
    if span.start_line >= 100_000 {
        let idx = (span.start_line / 100_000) as usize;
        let base = 100_000 * idx as u32;
        (idx as u32, span.start_line - base, span.start_col)
    } else {
        (0, span.start_line.max(1), span.start_col)
    }
}
```

Limitación: `Span` no tiene file_id y los módulos se desplazan `100000*n`; un módulo con ≥100000 líneas colisiona. Solución de fondo: `SourceId` en `Span` (post-v1).

### 5.7 Runtime trace

Independiente de DWARF:

- shadow stack TLS (o arena) con frames `{fn_id, line, col}`;
- tabla de funciones `{name, file, line, end_line}`;
- `cls_rt_enter/leave/call_site` sólo con `--trace`;
- error report con fuente embebida opcional (`--embed-source`).

Así el caret y los frames funcionan aunque se strippee el debug info.

## 6. Microcontroladores

- Targets v1: `thumbv7em-none-eabihf` (Cortex-M4F/M7) y `riscv32-unknown-elf`.
- AVR fuera de v1.
- `cls-aot-runtime` `no_std`:
  - arena estática en `.bss`/linker script;
  - `GlobalAlloc` bump o `internals-no-alloc`;
  - `panic=abort`;
  - hooks de UART/tiempo/RNG;
  - sin FFI, JSON, CMX, GC;
  - excepciones off o `setjmp` de newlib.
- `-Os`/`-Oz`, `--gc-sections`, LTO, strip; `llvm-size`.
- `Int` i64/Float f64 son caros; documentar y evaluar un perfil futuro `i32/f32`.
- QEMU para tests: `qemu-system-arm -M lm3s6965evb`, `qemu-system-riscv32 -M virt`.

## 7. LLVM JIT y costo de FFI

### 7.1 ¿LLVM puede ejecutar JIT?

Sí. LLVM tiene dos generaciones de JIT:

- **ORC JIT** (moderno): `LLJIT`, `LazyLLJIT`, capas de compilación; API C en
  `llvm-c/Orc.h` y API C++ en `llvm/ExecutionEngine/Orc`.
- **MCJIT** (legacy): la API histórica de LLVM-C
  (`LLVMCreateExecutionEngineForModule`); sigue existiendo pero no es el camino
  recomendado para código nuevo.

`lli` es el ejecutor JIT/interpreter de LLVM para IR.

Para CLS, **no hace falta** usar LLVM como JIT en esta fase:

- `clx run` ya tiene un JIT estable: CLS → WASM → wasmtime/Cranelift.
- Inkwell está orientado a construir IR y emitir objetos; no expone un wrapper
  completo de ORC. Para un JIT LLVM habría que usar `llvm-sys` + Orc C API o
  C++ ORC.
- Un JIT LLVM podría ser útil para el REPL o para evitar el objeto/executable
  intermedio, pero es un proyecto separado (P2 en el plan).

### 7.2 ¿LLVM reduce el costo de cruzar la frontera FFI?

Sí, pero no por “ser LLVM” en sí, sino por **eliminar capas**:

| Costo actual (JIT wasm) | AOT nativo con LLVM |
|---|---|
| Cruce WASM → host de wasmtime | Llamada nativa directa/indirecta |
| Wrapper dinámico `Linker::func_new` + `Val` | Prototipo LLVM tipado, sin boxing |
| `Cif::new` por llamada (libffi) | `Cif` cacheado o llamada indirecta tipada |
| Varias `Vec` por llamada | Slots/argumentos en registros/stack nativo |
| Traducción de offsets de memoria lineal ↔ host | Punteros de arena ya son direcciones host |
| Marshalling de `CString`/records | Igual, pero zero-copy para records/arrays/structs |

Órdenes de magnitud aproximados:

- JIT actual: **~300–800 ns** por llamada trivial (puede llegar a µs con strings).
- AOT con `Cif` cacheado: **~30–100 ns**.
- AOT con llamada indirecta tipada: **~2–10 ns** + marshalling.
- Callback C→CLS con thunk: **~5–15 ns**.

Lo que LLVM **no** puede eliminar:

- la llamada a través de una DLL/SO dinámica (PLT/GOT, caché, ABI);
- el marshalling de `CString`, `CStruct`, `CRecord`, `CArray`;
- la copia/terminación en NUL de strings;
- el costo del syscall si la función C hace I/O.

Si la función C está disponible como bitcode y se linkea con LTO, LLVM puede
inlinearla y eliminar la llamada; con una DLL externa, no. La ganancia grande
viene de sacar wasmtime/libffi del camino, no de la optimización del compilador.

Conclusión: AOT-3 debe priorizar **llamadas tipadas** y **Cif cacheado**; eso
reduce el FFI de µs a decenas de ns sin necesidad de LTO. El JIT actual puede
beneficiarse del mismo cambio de `Cif`/wrappers aunque no se migre a AOT.

## 8. Sandbox y seguridad

- AOT no tiene la memoria lineal aislada ni el epoch interruption de wasmtime.
- Un binario AOT con FFI corre con los privilegios del proceso.
- Política:
  - AOT sólo desktop/trusted;
  - browser/untrusted sigue en WASM;
  - `sandbox.allow*` se aplica en host modules, no es una barrera nativa;
  - para untrusted nativo, proceso separado + Job Objects/seccomp/seatbelt.
- `.cwasm`/objetos AOT son código nativo: tratar como binarios, firmar/verificar.
