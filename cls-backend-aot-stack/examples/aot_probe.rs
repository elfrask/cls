//! Imprime el estado del stack AOT detectado en el host.
//!
//! ```text
//! cargo run --example probe
//! ```

use cls_backend_aot_stack::AotStackCompile;
use cls_backend_api::BackendCompile;

fn main() {
    let backend = AotStackCompile::for_host();
    let status = backend.status();

    println!("backend:        {}", backend.id().as_str());
    println!("llvm prefix:    {:?}", status.prefix);
    println!("llvm version:   {:?}", status.version);
    println!("toolchain:      {}", status.toolchain_ready);
    println!("sdk:            {}", status.sdk_ready);
    println!("inkwell:        {}", status.inkwell_ready);
    println!("prefer inkwell: {}", backend.prefer_inkwell);
    if status.missing.is_empty() {
        println!("missing:        (ninguno)");
    } else {
        println!("missing:");
        for component in &status.missing {
            println!("  - {component}");
        }
    }
}
