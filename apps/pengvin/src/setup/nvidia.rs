use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use pengvin_gpu::external::dlss::ENGINE;
use pengvin_gpu::vk::dlssg::{self, NVML};
use pengvin_gpu::vk::host::MenuFacts;

use super::sdk::{fetch, verified};
use super::tool::{self, tool};
use crate::run::driver::{Gpu, gpus};
use crate::run::failure::{At, Failure};
use crate::run::{Reporter, child};

const D4R: &str = "https://codeload.github.com/HoppCX/d4r/tar.gz/e57ad1d69ae4d7a1b2b7e138073076c2d82dfe8b";
const KIT: &str = "https://github.com/countervolts/d4r/releases/download/v0.1.5/d4r-0.1.5-linux.zip";
const PROTON: &str =
    "https://github.com/GloriousEggroll/proton-ge-custom/releases/download/GE-Proton11-3/GE-Proton11-3.tar.gz";
const NVXRT: &str = "https://codeload.github.com/HoppCX/dlssg-amd/tar.gz/784abb8c43f1d0086690fdb0406feb8958f9b88e";
const SDK: &str = "https://raw.githubusercontent.com/NVIDIA/DLSS/9981c6350dc58c0ce21f024fd65e31e851c31689";
const FG: &str = "libnvidia-ngx-dlssg.so";
const FG_HASH: &str = "574839cae01c835de4d5845c36ca9cf75361f8160bd52397142c36a24e29e6f7";
const SHIM: &str = include_str!("../../../../crates/pengvin-nvml/src/lib.rs");
const SCALAR_MMA: &str = include_str!("../../../../patches/dlssg-amd-scalar-mma.patch");
const BUILD: &[tool::Need] = &[
    tool("curl", "curl", "curl", "curl"),
    tool("tar", "tar", "tar", "tar"),
    tool("bash", "bash", "bash", "bash"),
    tool("g++", "gcc", "gcc-c++", "g++"),
    tool("python3", "python", "python3", "python3"),
    tool("glslangValidator", "glslang", "glslang", "glslang-tools"),
    tool::module("vulkan", "vulkan-icd-loader", "vulkan-loader-devel", "libvulkan-dev"),
    tool::header("vulkan/vulkan.h", "vulkan-headers", "vulkan-headers", "libvulkan-dev"),
];

fn binary(path: &Path) -> bool {
    use std::io::Read;
    let mut header = [0; 20];
    fs::File::open(path)
        .and_then(|mut file| file.read_exact(&mut header))
        .is_ok()
        && header.starts_with(b"\x7fELF\x02\x01")
        && header[16..] == [3, 0, 62, 0]
}

fn model(dir: &Path) -> bool {
    let Some(manifest) = fs::read(dir.join("model.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
    else {
        return false;
    };
    let Some(files) = manifest["files"].as_object() else {
        return false;
    };
    manifest["preset"] == "M"
        && manifest["format"] == "D4RM0007"
        && [
            "offsets.bin",
            "weights16.bin",
            "weights8.bin",
            "enc0_m.spv",
            "dec0_m.spv",
        ]
        .iter()
        .all(|key| files.contains_key(*key))
        && files.iter().all(|(file, hash)| {
            Path::new(file).components().all(|c| matches!(c, Component::Normal(_)))
                && hash.as_str().is_some_and(|sha| verified(&dir.join(file), sha))
        })
}

fn models(dir: &Path) -> bool {
    model(&dir.join("m")) && model(&dir.join("m-ldr"))
}

pub fn dlss_ready(dir: &Path) -> bool {
    binary(&dir.join(ENGINE)) && models(dir) && receipt_matches(dir)
}

pub fn cache(dir: &Path) -> PathBuf {
    let cache = dir.join("cache");
    if cache.is_dir() {
        cache
    } else {
        std::env::var_os("NVXRT_CACHE")
            .map(PathBuf::from)
            .unwrap_or_else(|| pengvin_core::paths::home().join(".cache/nvxrt"))
    }
}

fn kernels(cache: &Path) -> bool {
    let Ok(stamp) = fs::read_to_string(cache.join("setup-done.txt")) else {
        return false;
    };
    let Ok(modules) = fs::read_to_string(cache.join(format!("modules-{}.txt", &FG_HASH[..16]))) else {
        return false;
    };
    stamp.lines().any(|line| line.starts_with(FG_HASH))
        && !modules.is_empty()
        && modules.lines().all(|line| {
            let mut fields = line.split_whitespace();
            let Some(hash) = fields.next() else {
                return false;
            };
            let folder = cache.join("kernels").join(hash);
            fields.next();
            let mut names = fields.peekable();
            names.peek().is_some()
                && names.all(|name| {
                    ["spv", "meta"]
                        .iter()
                        .all(|ext| folder.join(format!("{name}.{ext}")).is_file())
                })
        })
}

#[derive(Debug, PartialEq, Eq)]
struct Mma {
    matrix: bool,
    scalar: std::collections::BTreeSet<u32>,
}

impl Mma {
    fn of(gpus: &[Gpu]) -> Self {
        let mut matrix = gpus.is_empty();
        let mut scalar = std::collections::BTreeSet::new();
        for gpu in gpus {
            let id = gpu.device_id().unwrap_or_default();
            if dlssg::needs_scalar_mma(MenuFacts::resolve(gpu.vendor, id, "")) {
                scalar.insert(id);
            } else {
                matrix = true;
            }
        }
        Self { matrix, scalar }
    }

    fn installed(&self, cache: &Path) -> bool {
        let scalar = cache.join("scalar");
        (!self.matrix || kernels(cache))
            && (self.scalar.is_empty()
                || (self.scalar.iter().all(|id| scalar.join(id.to_string()).is_file()) && kernels(&scalar)))
    }
}

pub fn dlssg_ready(dir: &Path) -> bool {
    dlssg::library_in(dir).is_some_and(|lib| verified(&lib, FG_HASH))
        && Mma::of(&gpus()).installed(&cache(dir))
        && binary(&dir.join(NVML))
        && binary(&dir.join("nvxrt/libVkLayer_nvxrt.so"))
        && dir.join("nvxrt/nvxrt_layer.json").is_file()
        && receipt_matches(dir)
}

const RECEIPT: &str = ".pengvin-sha256";

fn receipt_matches(dir: &Path) -> bool {
    match fs::read_to_string(dir.join(RECEIPT)) {
        Ok(text) => {
            !text.is_empty()
                && text.lines().all(|line| {
                    line.split_once(' ').is_some_and(|(sha, name)| {
                        Path::new(name).components().all(|c| matches!(c, Component::Normal(_)))
                            && verified(&dir.join(name), sha)
                    })
                })
        }
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
    }
}

fn record(root: &Path, path: &Path, list: &mut String) -> std::io::Result<()> {
    if path.is_dir() {
        for item in fs::read_dir(path)? {
            record(root, &item?.path(), list)?;
        }
    } else {
        let name = path.strip_prefix(root).unwrap();
        list.push_str(&format!("{} {}\n", tool::sha256_of(path)?, name.display()));
    }
    Ok(())
}

fn publish(stage: &Path, dest: &Path) -> Result<(), Failure> {
    let mut list = String::new();
    record(stage, stage, &mut list).at(stage.display())?;
    fs::write(stage.join(RECEIPT), list).at(stage.display())?;
    if child::stopped() {
        return Err(Failure::Build("Installation cancelled".into()));
    }
    if !dest.exists() {
        return fs::rename(stage, dest).at(dest.display());
    }
    let backup = tempfile::tempdir_in(dest).at(dest.display())?;
    let entries = fs::read_dir(stage)
        .and_then(|it| it.collect::<std::io::Result<Vec<_>>>())
        .at(stage.display())?;
    let mut placed: Vec<(PathBuf, PathBuf)> = Vec::new();
    for src in entries {
        let to = dest.join(src.file_name());
        let old = backup.path().join(src.file_name());
        let replace = || -> std::io::Result<()> {
            if to.symlink_metadata().is_ok() {
                fs::rename(&to, &old)?;
            }
            fs::rename(src.path(), &to)
        };
        if let Err(error) = replace() {
            let backups = backup.keep();
            for (file, saved) in placed.into_iter().rev() {
                let _ = fs::rename(&file, stage.join(file.file_name().unwrap()));
                let _ = fs::rename(saved, file);
            }
            let _ = fs::rename(old, &to);
            return Err(Failure::Build(format!(
                "{}: {error}. Backups: {}",
                to.display(),
                backups.display()
            )));
        }
        placed.push((to, old));
    }
    Ok(())
}

fn run(cmd: &mut Command, reporter: &Reporter) -> Result<(), Failure> {
    tool::shows(cmd, reporter).map_err(Failure::Build)
}

fn unpack(work: &Path, url: &str, sha: &str, name: &str, reporter: &Reporter) -> Result<PathBuf, Failure> {
    let archive = work.join(format!("{name}.tar.gz"));
    fetch(url, sha, &archive, reporter)?;
    let dir = work.join(name);
    fs::create_dir(&dir).at(dir.display())?;
    run(
        Command::new("tar")
            .args(["-xzf"])
            .arg(archive)
            .args(["--strip-components=1", "-C"])
            .arg(&dir),
        reporter,
    )?;
    Ok(dir)
}

fn requirements() -> Result<(), Failure> {
    tool::require("DLSS", &[tool("unzip", "unzip", "unzip", "unzip")])?;
    let cache = std::env::var_os("D4R_CACHE_DIR").map(PathBuf::from).unwrap_or_else(|| {
        std::env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| pengvin_core::paths::home().join(".cache"))
            .join("d4r")
    });
    if !cache.join("nvidia/_nvngx.dll").is_file() && !["7zz", "7za"].into_iter().any(crate::run::plan::on_path) {
        tool::require("DLSS", &[tool("7z", "7zip", "7zip", "7zip")])?;
    }
    if !Command::new("python3")
        .args(["-c", "import numpy"])
        .status()
        .at("python3")?
        .success()
    {
        return Err(Failure::Requirement(
            "DLSS requires Python NumPy (python-numpy or python3-numpy).".into(),
        ));
    }
    Ok(())
}

fn build_models(work: &Path, stage: &Path, reporter: &Reporter) -> Result<(), Failure> {
    reporter.installing("Downloading the DLSS model builder…");
    let zip = work.join("kit.zip");
    fetch(
        KIT,
        "a9c2e455c8eca286cd11bae73061411a2668e9505365b831375331765b4733df",
        &zip,
        reporter,
    )?;
    run(Command::new("unzip").arg("-q").arg(zip).current_dir(work), reporter)?;
    let src = work.join("source");
    let mut probe = Command::new("bash");
    probe
        .arg(src.join("packaging/build_engine_models.sh"))
        .arg("--find-proton");
    let found = tool::output(probe).map_err(Failure::Build)?;
    let proton = if found.is_empty() {
        reporter.installing("Downloading GE-Proton for DLSS…");
        unpack(
            work,
            PROTON,
            "861c2edc8d40d051fb1e7a692deb953be52bd339c46d90f2b7dde50ddad91266",
            "proton",
            reporter,
        )?
    } else {
        PathBuf::from(found)
    };
    reporter.installing("Preparing NVIDIA DLSS and NGX…");
    run(
        Command::new("bash")
            .args(["install.sh", "--no-engine"])
            .current_dir(work)
            .env("TMPDIR", work),
        reporter,
    )?;
    let bin = work.join("d4r/tools/models/bin");
    let app = work.join("app");
    let capture = work.join("capture");
    let prefix = work.join("prefix");
    for folder in [&app, &prefix, &capture.join("replay")] {
        fs::create_dir_all(folder).at(folder.display())?;
    }
    let exe = "d3d12_dlss_harness.exe";
    fs::rename(bin.join(exe), app.join(exe)).at(exe)?;
    for dll in ["d3d12.dll", "d3d12core.dll"] {
        fs::rename(work.join(dll), app.join(dll)).at(dll)?;
    }
    reporter.installing("Preparing DLSS Preset M…");
    let model_tools = src.join("packaging/model_tools.py");
    let windows = |path: &Path| format!("Z:{}", path.to_string_lossy().replace('/', "\\"));
    let steam = proton
        .ancestors()
        .nth(2)
        .filter(|root| root.join("steamapps").is_dir())
        .map(Path::to_owned)
        .unwrap_or_else(|| pengvin_core::paths::home().join(".local/share/Steam"));
    run(
        Command::new("python3")
            .arg(&model_tools)
            .args(["run", "--log"])
            .arg(capture.join("run.log"))
            .args(["--timeout", "900", "--"])
            .arg(proton.join("proton"))
            .arg("run")
            .arg(app.join(exe))
            .arg(windows(&work.join("d4r/nvngx.dll")))
            .arg(windows(&capture.join("out.raw")))
            .args(["1", "640", "360", "1280", "720"])
            .current_dir(&app)
            .env("STEAM_COMPAT_CLIENT_INSTALL_PATH", steam)
            .env("STEAM_COMPAT_DATA_PATH", prefix)
            .env("PROTON_FORCE_NVAPI", "1")
            .env("DXVK_NVAPI_GPU_ARCH", "AD100")
            .env("WINEDLLOVERRIDES", "d3d12=n,b;d3d12core=n,b;d4r12core=n,b")
            .env("D4R_ENGINE", "0")
            .env("D4R_SHIM_GPU_INPUT_WAIT", "0")
            .env("D4R_DLSS_PRESET", "13")
            .env("D4R_HARNESS_CREATE_FLAGS", "0x4B")
            .env("D4R_SHIM_LOG", windows(&capture.join("shim.log")))
            .env("D4R_CUDA_TRACE", windows(&capture.join("cuda.log")))
            .env("D4R_CUDA_VERBOSE", "1")
            .env("D4R_CUDA_REPLAY_DUMP_DIR", capture.join("replay"))
            .env("D4R_CUDA_REPLAY_DUMP_LIMIT", "60"),
        reporter,
    )?;
    run(
        Command::new("python3")
            .arg(&model_tools)
            .arg("capture")
            .arg(&capture)
            .arg("m"),
        reporter,
    )?;
    let path = std::env::var_os("PATH").unwrap_or_default();
    let path = std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(&path)))
        .map_err(|e| Failure::Build(e.to_string()))?;
    for (name, phase) in [("m", "Building DLSS for HDR…"), ("m-ldr", "Building DLSS for SDR…")] {
        reporter.installing(phase);
        let mut compile = Command::new("python3");
        compile
            .arg(src.join("engine/compile_m.py"))
            .arg(&capture)
            .arg(stage.join(name))
            .env("PATH", &path);
        if name == "m-ldr" {
            compile.arg("--ldr");
        }
        run(&mut compile, reporter)?;
    }
    if !models(stage) {
        return Err(Failure::Build("DLSS Preset M verification failed".into()));
    }
    Ok(())
}

pub fn dlss(dir: &Path, reporter: &Reporter) -> Result<(), Failure> {
    if dlss_ready(dir) {
        reporter.note("DLSS is up to date.");
        return Ok(());
    }
    tool::require("DLSS", BUILD)?;
    let needs_models = !models(dir);
    if needs_models {
        requirements()?;
    }
    let temp = tempfile::tempdir_in(dir.parent().unwrap()).at(dir.display())?;
    let work = temp.path().canonicalize().at(dir.display())?;
    let stage = work.join("install");
    fs::create_dir(&stage).at(stage.display())?;
    reporter.installing("Building the DLSS Vulkan engine…");
    let src = unpack(
        &work,
        D4R,
        "d7fb70b83a151d9ffcf2d81516fb8c2ae7d70f0943a0cb16ee25d0cda61fe949",
        "source",
        reporter,
    )?;
    run(Command::new("bash").arg("engine/build.sh").current_dir(&src), reporter)?;
    fs::rename(src.join("build/native-engine").join(ENGINE), stage.join(ENGINE)).at(ENGINE)?;
    if !binary(&stage.join(ENGINE)) {
        return Err(Failure::Build("DLSS engine verification failed".into()));
    }
    if needs_models {
        build_models(&work, &stage, reporter)?;
    }
    publish(&stage, dir)
}

pub fn dlssg(dir: &Path, reporter: &Reporter) -> Result<(), Failure> {
    if dlssg_ready(dir) {
        reporter.note("DLSS Frame Generation is up to date.");
        return Ok(());
    }
    tool::require("DLSS Frame Generation", BUILD)?;
    tool::require(
        "DLSS Frame Generation",
        &[
            tool("make", "make", "make", "make"),
            tool("rustc", "rust", "rust", "rustc"),
        ],
    )?;
    let mma = Mma::of(&gpus());
    if !mma.scalar.is_empty() {
        tool::require("DLSS Frame Generation", &[tool("patch", "patch", "patch", "patch")])?;
    }
    let temp = tempfile::tempdir_in(dir.parent().unwrap()).at(dir.display())?;
    let work = temp.path().canonicalize().at(dir.display())?;
    let stage = work.join("install");
    let layer = stage.join("nvxrt");
    fs::create_dir_all(&layer).at(layer.display())?;
    reporter.installing("Downloading DLSS-G…");
    fetch(
        &format!("{SDK}/LICENSE.txt"),
        "d4216e39ebef5f9b50a6712ebb37beeb5379862a67733a9999c651f21592aaf0",
        &stage.join("LICENSE.txt"),
        reporter,
    )?;
    fetch(
        &format!("{SDK}/lib/Linux_x86_64/rel/{FG}.310.9.16"),
        FG_HASH,
        &stage.join(FG),
        reporter,
    )?;
    let src = unpack(
        &work,
        NVXRT,
        "1cc1e92513c3a6bd0c64def7f62fdf1db530f322a6b8306fc1305df216c480ee",
        "source",
        reporter,
    )?;
    if !mma.scalar.is_empty() {
        let patch = work.join("scalar-mma.patch");
        fs::write(&patch, SCALAR_MMA).at(patch.display())?;
        run(
            Command::new("patch")
                .args(["--batch", "--fuzz=0", "-p1", "-s", "-d"])
                .arg(&src)
                .arg("-i")
                .arg(&patch),
            reporter,
        )?;
    }
    reporter.installing("Building the DLSS-G Vulkan layer…");
    fs::write(work.join("nvml.rs"), SHIM).at("nvml.rs")?;
    run(
        Command::new("rustc")
            .args([
                "--crate-type=cdylib",
                "--edition=2024",
                "-O",
                "-C",
                "link-arg=-Wl,-soname,libnvidia-ml.so.1",
                "nvml.rs",
                "-o",
            ])
            .arg(stage.join(NVML))
            .current_dir(&work),
        reporter,
    )?;
    run(Command::new("make").arg("-j2").current_dir(src.join("nvxrt")), reporter)?;
    for name in ["libVkLayer_nvxrt.so", "nvxrt_layer.json"] {
        fs::rename(src.join("nvxrt/build").join(name), layer.join(name)).at(name)?;
    }
    reporter.installing("Compiling DLSS-G kernels…");
    let cache = stage.join("cache");
    let translate = |target: &Path| {
        let mut cmd = Command::new("bash");
        cmd.arg(src.join("tools/dlssg-setup"))
            .arg(stage.join(FG))
            .arg(target)
            .env_remove("PTXC_SCALAR_MMA")
            .env_remove("NVXRT_T1_DIR");
        cmd
    };
    if mma.matrix {
        run(&mut translate(&cache), reporter)?;
    }
    if !mma.scalar.is_empty() {
        let scalar = cache.join("scalar");
        run(
            translate(&scalar).env("PTXC_SCALAR_MMA", "1").env("NVXRT_T1_DIR", work.join("no-t1")),
            reporter,
        )?;
        for device in mma.scalar {
            let marker = scalar.join(device.to_string());
            fs::write(&marker, []).at(marker.display())?;
        }
    }
    if !dlssg_ready(&stage) {
        return Err(Failure::Build("DLSS Frame Generation verification failed".into()));
    }
    publish(&stage, dir)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::{Gpu, Mma};
    use crate::run::driver::AMD;

    fn gpu(vendor: u32, device: &str, boot: bool, memory: u64) -> Gpu {
        Gpu {
            sysfs: PathBuf::new(),
            vendor,
            device: device.to_owned(),
            revision: String::new(),
            boot,
            memory,
        }
    }

    #[test]
    fn dlssg_prepares_kernels_for_every_selectable_gpu() {
        let rx6950 = |boot| gpu(AMD, "0x73a5", boot, 16 << 30);
        let rx7900 = |boot| gpu(AMD, "0x744c", boot, 24 << 30);
        let rx9070 = |boot| gpu(AMD, "0x7550", boot, 16 << 30);
        let rdna2_igpu = gpu(AMD, "0x164e", false, 512 << 20);
        let rdna3_igpu = gpu(AMD, "0x15bf", false, 512 << 20);
        let rtx4090 = |boot| gpu(0x10de, "0x2684", boot, 24 << 30);
        let cases: [(_, _, _, &[u32]); 7] = [
            ("RDNA 2 card", vec![rx6950(true)], false, &[0x73a5]),
            ("RDNA 2 card, RDNA 3 iGPU", vec![rdna3_igpu.clone(), rx6950(true)], true, &[0x73a5]),
            ("RDNA 2 card, no boot flag", vec![rdna3_igpu, rx6950(false)], true, &[0x73a5]),
            ("RDNA 3 card, RDNA 2 iGPU", vec![rdna2_igpu.clone(), rx7900(true)], true, &[0x164e]),
            ("RDNA 4 card", vec![rx9070(true)], true, &[]),
            ("NVIDIA boot, RDNA 2 iGPU", vec![rdna2_igpu, rtx4090(true)], true, &[0x164e]),
            ("no GPU found", vec![], true, &[]),
        ];
        for (what, gpus, matrix, scalar) in cases {
            let want = Mma { matrix, scalar: scalar.iter().copied().collect() };
            assert_eq!(Mma::of(&gpus), want, "{what}");
        }
    }
}
