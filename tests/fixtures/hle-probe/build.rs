fn main() {
    println!("cargo:rustc-link-arg-cdylib=/DELAYLOAD:pengvin-probe-delayed.dll");
    println!("cargo:rustc-link-lib=delayimp");
}
