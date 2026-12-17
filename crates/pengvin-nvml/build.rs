// NVIDIA's frame generation library opens NVML by its soname: PengVIn loads this library by path first, and the
// library's dlopen("libnvidia-ml.so.1") then finds it among the loaded ones.
fn main() {
    println!("cargo:rustc-cdylib-link-arg=-Wl,-soname,libnvidia-ml.so.1");
}
