//! Resolves a GitHub release asset and prints the install plan as JSON.
//!
//! This only queries the GitHub API; it never downloads an archive.
//!
//! Run with:
//! `cargo run --manifest-path cls-toolchain/Cargo.toml --example plan -- 23.1.6`

fn main() {
    let version = std::env::args()
        .nth(1)
        .unwrap_or_else(|| cls_toolchain::RECOMMENDED_LLVM_VERSION.to_owned());
    let request = cls_toolchain::InstallRequest::new(version).with_dry_run(true);

    match cls_toolchain::plan_install(&request) {
        Ok(plan) => {
            println!(
                "{}",
                serde_json::to_string_pretty(&plan).expect("serialize plan")
            );
            for note in &plan.notes {
                eprintln!("note: {note}");
            }
        }
        Err(error) => {
            eprintln!("could not plan LLVM install: {error}");
            std::process::exit(1);
        }
    }
}
