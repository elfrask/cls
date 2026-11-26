//! Spike de inkwell (detrás de `--features inkwell`).
//!
//! **No se compila en el build por defecto.** Requiere:
//!
//! * un SDK LLVM completo (llvm-config, headers C++ `llvm/IR/Module.h` y
//!   librerías enlazables), no alcanza el instalador oficial de Windows;
//! * `LLVM_SYS_231_PREFIX` apuntando al prefijo del SDK (llvm-sys 231.x);
//! * ejecutar `cargo test --features inkwell`.
//!
//! En la máquina de desarrollo actual `C:\Program Files\LLVM` es sólo un
//! toolchain (clang/lld/LLVM-C.dll), así que este test se saltea por completo:
//! el archivo queda vacío cuando la feature está apagada.

#![cfg(feature = "inkwell")]
#![forbid(unsafe_code)]

use cls_backend_aot_stack::AotStackCompile;
use inkwell::context::Context;

#[test]
fn creates_and_verifies_a_minimal_module() {
    // Fuerza el enlace del crate y de sus libs nativas (zlib/zstd).
    let _ = AotStackCompile::for_host();

    let context = Context::create();
    let module = context.create_module("cls_inkwell_spike");
    let i32_type = context.i32_type();
    let main_type = i32_type.fn_type(&[], false);
    let main = module.add_function("main", main_type, None);
    let entry = context.append_basic_block(main, "entry");

    let builder = context.create_builder();
    builder.position_at_end(entry);
    let value = i32_type.const_int(42, false);
    builder
        .build_return(Some(&value))
        .expect("builder.build_return");

    module.verify().expect("module.verify()");

    let ir = module.print_to_string().to_string();
    assert!(ir.contains("define i32 @main()"), "IR inesperado:\n{ir}");
    assert!(module.get_function("main").is_some());
}
