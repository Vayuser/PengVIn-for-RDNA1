use super::{CUT, NO_PATH, Symbols, WHOLE};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Code {
    Title,
    Injected,
    Runtime,
    Driver,
    Kernel,
    Libs,
    Profiler,
}

impl Code {
    pub const ALL: [Code; 7] = [Code::Title, Code::Injected, Code::Runtime, Code::Driver, Code::Kernel, Code::Libs, Code::Profiler];

    pub fn name(self) -> &'static str {
        match self {
            Self::Title => "the title's code",
            Self::Injected => "our code in the title",
            Self::Runtime => "our runtime",
            Self::Driver => "the card's driver",
            Self::Kernel => "the kernel",
            Self::Libs => "libraries",
            Self::Profiler => "the profiler",
        }
    }

    pub fn short(self) -> &'static str {
        match self {
            Self::Title => "title",
            Self::Injected => "our stubs",
            Self::Runtime => "runtime",
            Self::Driver => "driver",
            Self::Kernel => "kernel",
            Self::Libs => "libs",
            Self::Profiler => "profiler",
        }
    }

    pub fn ours(self) -> bool {
        !matches!(self, Self::Title | Self::Profiler)
    }
}

pub fn profiler(name: &str, module: &str) -> bool {
    module == "[probe thunks]"
        || name.contains("pengvin_gpu::vk::probe::")
        || (name.contains("pengvin_probe::") && !name.contains("::sync::"))
        || name.starts_with("radv_pv_")
        || (name.starts_with("radv_") && name.ends_with("PENGVIN") && (name.contains("Stamps") || name.contains("Tag") || name.contains("ProbeHooks")))
}

fn code(symbols: &Symbols, function: u32) -> Code {
    let (name, module) = (symbols.name(function), symbols.module(function));
    if profiler(name, module) {
        return Code::Profiler;
    }
    if symbols.in_title(function) {
        return Code::Title;
    }
    match module {
        "pengvin" => Code::Runtime,
        "[our code in the title]" => Code::Injected,
        "[kernel]" => Code::Kernel,
        module if module.starts_with("libvulkan_") || module.starts_with("libdrm") => Code::Driver,
        _ => Code::Libs,
    }
}

pub struct Whose {
    pub of_function: Vec<Code>,
    pub of_path: Vec<Code>,
    pub entry: Vec<u32>,
    pub titled: Vec<bool>,
}

impl Whose {
    pub fn of(symbols: &Symbols) -> Self {
        let of_function: Vec<Code> = (0..symbols.functions.len() as u32).map(|function| code(symbols, function)).collect();
        let paths = symbols.path_parent.len();
        let mut of_path = vec![Code::Libs; paths];
        let mut entry = vec![u32::MAX; paths];
        let mut titled = vec![false; paths];
        let mut probed = vec![false; paths];
        for path in 2..paths {
            let parent = symbols.path_parent[path];
            let function = symbols.path_function[path];
            let own = of_function.get(function as usize).copied().unwrap_or(Code::Libs);
            let above = if parent == NO_PATH || parent == WHOLE || parent == CUT { None } else { Some(parent as usize) };
            probed[path] = own == Code::Profiler || above.is_some_and(|above| probed[above]);
            of_path[path] = if probed[path] { Code::Profiler } else { own };
            titled[path] = own == Code::Title || parent == CUT || above.is_some_and(|above| titled[above]);
            entry[path] = match (own, above) {
                (Code::Title, _) => u32::MAX,
                (_, Some(above)) if entry[above] != u32::MAX => entry[above],
                _ if titled[path] => function,
                _ => u32::MAX,
            };
        }
        Self { of_function, of_path, entry, titled }
    }
}
