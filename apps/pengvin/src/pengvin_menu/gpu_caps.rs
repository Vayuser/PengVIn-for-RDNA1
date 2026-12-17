#![allow(unsafe_code, non_snake_case)]

use super::sys;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use pengvin_gpu::vk::host::{Card, Dp4a, MenuFacts};
pub use pengvin_gpu::vk::host::Rdna;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum UpscalerBackend {
    Native = 0,
    Dlss = 1,
    Fsr3 = 2,
    Fsr4 = 3,
    XeSS = 4,
    Sgsr2 = 5,
    BuiltIn = 6,
}

impl UpscalerBackend {
    pub fn from_i32(v: i32) -> Self {
        match v {
            1 => Self::Dlss,
            2 => Self::Fsr3,
            3 => Self::Fsr4,
            4 => Self::XeSS,
            5 => Self::Sgsr2,
            6 => Self::BuiltIn,
            _ => Self::Native,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Native => "Off (Native)",
            Self::Dlss => "NVIDIA DLSS",
            Self::Fsr3 => "AMD FSR 3.1",
            Self::Fsr4 => "AMD FSR 4",
            Self::XeSS => "Intel XeSS",
            Self::Sgsr2 => "Qualcomm SGSR 2",
            Self::BuiltIn => "Built-in TAAU",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Verdict {
    pub supported: bool,
    pub reason: &'static str,
}

impl Verdict {
    pub const fn ok() -> Self { Self { supported: true, reason: "" } }
    pub const fn no(reason: &'static str) -> Self { Self { supported: false, reason } }
}

#[derive(Clone, Debug)]
pub struct GpuCaps {
    pub adapter_name: String,
    pub card: Card,
    pub tensor_cores: bool,
    pub amd_rdna: Rdna,
    pub dlss_dll: Option<(PathBuf, Vec<u32>)>,
    pub dlss_verdict: Verdict,
    dlssg: bool,
    pub fsr3_verdict: Verdict,
    pub fsr4_verdict: Verdict,
    pub xess_verdict: Verdict,
    pub sgsr2_verdict: Verdict,
    pub anr_fg_verdict: Verdict,
    pub fsr3_fg_verdict: Verdict,
    pub reflex_verdict: Verdict,
}

static CAPS: OnceLock<GpuCaps> = OnceLock::new();

fn at_least(v: &[u32], min: &[u32]) -> bool {
    for (i, &m) in min.iter().enumerate() {
        let x = v.get(i).copied().unwrap_or(0);
        if x != m {
            return x > m;
        }
    }
    true
}

fn query_primary_gpu() -> (String, MenuFacts, Card) {
    match pengvin_gpu::vk::VkContext::global() {
        Ok(ctx) => {
            let host = ctx.host();
            (ctx.device_name.clone(), host.menu, host.card)
        }
        Err(_) => (
            String::from("Unknown Vulkan GPU"),
            MenuFacts::NONE,
            Card { vendor: 0, device: 0, pipeline_cache_uuid: [0; 16] },
        ),
    }
}

fn read_file_version(path: &Path) -> Vec<u32> {
    let Ok(bytes) = std::fs::read(path) else {
        return Vec::new();
    };
    let Some(ver) = pengvin_win32::version::file_version(&bytes) else {
        return Vec::new();
    };
    ver.split('.')
        .filter_map(|p| p.trim().parse::<u32>().ok())
        .collect()
}

fn search_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let exe_d = sys::exe_dir();
    let data_d = super::data_dir();
    for d in [
        exe_d.clone(),
        exe_d.join("upscalers"),
        data_d.clone(),
        data_d.join("upscalers"),
    ] {
        if d.is_dir() && !dirs.contains(&d) {
            dirs.push(d);
        }
    }
    let settings = crate::settings::get();
    for d in settings.game.iter().map(|game| game.to_path_buf()).chain([settings.paths.fsr4()]) {
        if d.is_dir() && !dirs.contains(&d) {
            dirs.push(d);
        }
    }
    dirs
}

fn find_dll(dirs: &[PathBuf], names: &[&str]) -> Option<(PathBuf, Vec<u32>)> {
    for d in dirs {
        for &n in names {
            let p = d.join(n);
            if p.is_file() {
                let ver = read_file_version(&p);
                return Some((p, ver));
            }
        }
    }
    None
}

fn probe() -> GpuCaps {
    let (adapter_name, menu, card) = query_primary_gpu();
    let rdna = menu.rdna;

    let dirs = search_dirs();
    let dlss_dll = find_dll(&dirs, &["nvngx_dlss.dll"]);
    let dlssg_dll = find_dll(&dirs, &["nvngx_dlssg.dll", "sl.dlss_g.dll"]);
    let fsr4_dll = find_dll(
        &dirs,
        &[
            "amd_fidelityfx_upscaler_vk.dll",
            "amd_fidelityfx_upscaler_dx12.dll",
            "amd_fidelityfx_loader_dx12.dll",
        ],
    )
    .filter(|(_, ver)| at_least(ver, &[4]));

    let dlss_verdict = if crate::setup::Step::Dlss.installed(crate::settings::get()) {
        Verdict::ok()
    } else {
        Verdict::no("Install DLSS Preset M in Setup.")
    };

    let fsr3_verdict = Verdict::ok();

    let fsr4_verdict = if !menu.radeon {
        Verdict::no("AMD FSR 4 (ML) requires an AMD Radeon RDNA 2+ GPU (unsupported on NVIDIA/Intel).")
    } else if rdna == Rdna::None {
        Verdict::no("AMD FSR 4 (ML) requires AMD RDNA 2 or newer.")
    } else if let Some((_, ref ver)) = fsr4_dll {
        if rdna == Rdna::Rdna3 && !at_least(ver, &[4, 1, 1]) {
            Verdict::no("FSR 4 on RDNA 3 requires FSR 4.1.1 or newer.")
        } else if rdna == Rdna::Rdna2 && !at_least(ver, &[4, 1, 2]) {
            Verdict::no("FSR 4 on RDNA 2 requires FSR 4.1.2 or newer.")
        } else {
            Verdict::ok()
        }
    } else {
        // Supported on AMD RDNA 2/3/4 hardware (e.g. RX 7900 XTX RDNA 3 via PengVIn FSR 4 / CrossScaler)
        Verdict::ok()
    };

    let xess_verdict = match menu.dp4a {
        _ if !crate::settings::get().verified_xess() => Verdict::no("Install Intel XeSS in Setup."),
        Dp4a::RadeonBeforeRdna2 => Verdict::no("Intel XeSS requires DP4a (AMD RDNA 2 or newer)."),
        Dp4a::GeforceBeforeGtx10 => Verdict::no("Intel XeSS requires DP4a (NVIDIA GTX 10-series or newer)."),
        // Intel XeSS works across AMD RDNA2+, NVIDIA GTX 10+/RTX, and Intel Arc (XMX / DP4a)
        Dp4a::Present => Verdict::ok(),
    };

    let sgsr2_verdict = Verdict::ok();

    let anr_fg_verdict = if !menu.tensor_cores {
        Verdict::no("NVIDIA ANR / DLSS-G Frame Generation requires an NVIDIA RTX GPU.")
    } else if !menu.optical_flow && dlssg_dll.is_none() {
        Verdict::no("NVIDIA ANR / DLSS-G requires RTX 40-series+ optical flow or nvngx_dlssg.dll.")
    } else {
        Verdict::ok()
    };

    let fsr3_fg_verdict = Verdict::ok();

    let reflex_verdict = if !menu.reflex {
        Verdict::no("NVIDIA Reflex Low Latency requires an NVIDIA GPU.")
    } else {
        Verdict::ok()
    };

    let caps = GpuCaps {
        adapter_name,
        card,
        tensor_cores: menu.tensor_cores,
        amd_rdna: rdna,
        dlss_dll,
        dlss_verdict,
        dlssg: crate::settings::get().prepare_dlssg(),
        fsr3_verdict,
        fsr4_verdict,
        xess_verdict,
        sgsr2_verdict,
        anr_fg_verdict,
        fsr3_fg_verdict,
        reflex_verdict,
    };

    super::log(&format!(
        "gpu_caps (Vulkan): adapter={:?} pci={:04x}:{:04x} tensor_cores={} rdna={:?} | DLSS={} FSR3={} FSR4={} XeSS={} ANR_FG={} Reflex={}",
        caps.adapter_name,
        caps.card.vendor,
        caps.card.device,
        caps.tensor_cores,
        caps.amd_rdna,
        caps.dlss_verdict.supported,
        caps.fsr3_verdict.supported,
        caps.fsr4_verdict.supported,
        caps.xess_verdict.supported,
        caps.anr_fg_verdict.supported,
        caps.reflex_verdict.supported,
    ));
    caps
}

pub fn get() -> &'static GpuCaps {
    CAPS.get_or_init(probe)
}

pub fn backend_verdict(b: UpscalerBackend) -> &'static Verdict {
    let c = get();
    match b {
        UpscalerBackend::Native | UpscalerBackend::Sgsr2 | UpscalerBackend::BuiltIn => &c.sgsr2_verdict,
        UpscalerBackend::Dlss => &c.dlss_verdict,
        UpscalerBackend::Fsr3 => &c.fsr3_verdict,
        UpscalerBackend::Fsr4 => &c.fsr4_verdict,
        UpscalerBackend::XeSS => &c.xess_verdict,
    }
}

pub fn supported_upscalers() -> Vec<UpscalerBackend> {
    let all = [
        UpscalerBackend::Native,
        UpscalerBackend::Fsr4,
        UpscalerBackend::Fsr3,
        UpscalerBackend::Dlss,
        UpscalerBackend::XeSS,
        UpscalerBackend::BuiltIn,
    ];
    all.into_iter()
        .filter(|&b| backend_verdict(b).supported)
        .collect()
}

pub fn supported_fg_backends() -> Vec<i32> {
    let mut out = vec![0];
    let settings = crate::settings::get();
    if get().fsr3_fg_verdict.supported && settings.paths.fsr4().join(pengvin_hle::modules::fidelityfx::FRAMEGEN_DLL).is_file() {
        out.push(1);
    }
    if get().dlssg {
        out.extend([2, 3]);
    }
    if pengvin_gpu::vk::dlssg::xefg::available() {
        out.push(4);
    }
    out
}

pub fn dlss_version_str() -> String {
    match &get().dlss_dll {
        Some((_, v)) if !v.is_empty() => v.iter().map(|n| n.to_string()).collect::<Vec<_>>().join("."),
        _ => String::from("runtime"),
    }
}
