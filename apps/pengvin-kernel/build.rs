use std::path::PathBuf;
use std::process::Command;

fn main() {
    let source = "src/probes.bpf.c";
    println!("cargo:rerun-if-changed={source}");
    let out = PathBuf::from(std::env::var("OUT_DIR").expect("cargo sets OUT_DIR")).join("probes.bpf.o");
    let mut clang = Command::new("clang");
    clang.args(["-O2", "-g", "-target", "bpf", "-D__TARGET_ARCH_x86", "-Wall", "-Werror"]);
    // Debian and Ubuntu keep asm/types.h in a multiarch dir that clang's bpf target does not search.
    let arch = std::env::var("CARGO_CFG_TARGET_ARCH").expect("cargo sets CARGO_CFG_TARGET_ARCH");
    let multiarch = PathBuf::from(format!("/usr/include/{arch}-linux-gnu"));
    if multiarch.is_dir() {
        clang.arg("-idirafter").arg(multiarch);
    }
    let built = clang.args(["-c", source, "-o"]).arg(&out).status();
    match built {
        Ok(status) if status.success() => {}
        Ok(status) => panic!("clang could not build the kernel probes ({status})"),
        Err(why) => panic!("clang, which builds the kernel probes, could not run: {why}"),
    }
    println!("cargo:rustc-link-lib=dylib=bpf");
}
