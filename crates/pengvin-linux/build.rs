fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=CARGO_ENCODED_RUSTFLAGS");
    println!("cargo:rustc-check-cfg=cfg(profile_generate)");
    let flags = std::env::var("CARGO_ENCODED_RUSTFLAGS").unwrap_or_default();
    let instrumented = flags.split('\x1f').any(|flag| {
        flag.trim_start_matches("-C")
            .starts_with("profile-generate")
    });
    if instrumented {
        println!("cargo:rustc-cfg=profile_generate");
    }
}
