//! Prints the machine's LLVM detection state as JSON.
//!
//! Run with:
//! `cargo run --manifest-path cls-toolchain/Cargo.toml --example probe`

fn main() {
    let probe = cls_toolchain::probe();
    match serde_json::to_string_pretty(&probe) {
        Ok(json) => println!("{json}"),
        Err(error) => eprintln!("could not serialize probe: {error}"),
    }

    if let Some(found) = &probe.found {
        eprintln!(
            "found prefix={} version={} sdk_ready={} inkwell_ready={} toolchain_ready={}",
            found.prefix.display(),
            found.version.as_deref().unwrap_or("unknown"),
            cls_toolchain::sdk_ready(found),
            cls_toolchain::inkwell_ready(found),
            cls_toolchain::toolchain_ready(found),
        );
        let missing = cls_toolchain::missing_components(found);
        if !missing.is_empty() {
            eprintln!("missing: {}", missing.join(", "));
        }
    } else {
        eprintln!("no LLVM installation found");
    }
}
