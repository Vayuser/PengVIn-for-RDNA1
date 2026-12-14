use pengvin_probe::facts::{self, Command as Kind};

use super::card::{Card, Command};
use super::{Recording, Symbols};

pub const NAME_SITE: u64 = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Owner {
    Title,
    Ours,
    Library,
    Unknown,
}

impl Owner {
    pub const ALL: [Owner; 4] = [Owner::Title, Owner::Ours, Owner::Library, Owner::Unknown];

    pub fn name(self) -> &'static str {
        match self {
            Self::Title => "the title's own work",
            Self::Ours => "what we add to run it",
            Self::Library => "the upscaler's library",
            Self::Unknown => "not told apart",
        }
    }

    pub fn short(self) -> &'static str {
        match self {
            Self::Title => "title",
            Self::Ours => "ours",
            Self::Library => "upscaler",
            Self::Unknown => "untold",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Asks {
    Nothing,
    Draws,
    Clears,
    Copies,
    Resolves,
    Transitions,
    Queries,
    Builds,
}

fn asks(entry: &str) -> Asks {
    let entry = super::text::import(entry);
    let call = entry.rsplit('.').next().unwrap_or(&entry);
    match call {
        "clear_state" => Asks::Nothing,
        "resolve_queries" | "begin_query" | "end_query" => Asks::Queries,
        call if call.starts_with("draw") || call.starts_with("dispatch") || call.starts_with("execute_indirect") || call == "execute_bundle" => Asks::Draws,
        call if call.starts_with("clear_") => Asks::Clears,
        call if call.starts_with("copy_") || call.starts_with("fill") || call.starts_with("write") || call == "zero" => Asks::Copies,
        "resolve" => Asks::Resolves,
        "barrier" | "barrier_groups" => Asks::Transitions,
        call if call.contains("AccelerationStructure") => Asks::Builds,
        _ => Asks::Nothing,
    }
}

fn family(kind: Kind) -> Asks {
    match kind {
        Kind::Draw | Kind::DrawIndexed | Kind::DrawIndirect | Kind::DrawIndexedIndirect | Kind::Mesh | Kind::MeshIndirect | Kind::Dispatch | Kind::DispatchIndirect | Kind::TraceRays => Asks::Draws,
        Kind::ClearColor | Kind::ClearDepth | Kind::ClearAttachments => Asks::Clears,
        Kind::CopyBuffer | Kind::CopyImage | Kind::CopyBufferImage | Kind::CopyImageBuffer | Kind::Fill | Kind::Update => Asks::Copies,
        Kind::Resolve => Asks::Resolves,
        Kind::Barrier | Kind::Flush => Asks::Transitions,
        Kind::Query | Kind::Timestamp => Asks::Queries,
        Kind::BuildStructure | Kind::CopyStructure => Asks::Builds,
        _ => Asks::Nothing,
    }
}

pub fn shaded(kind: Option<Kind>) -> bool {
    kind.is_some_and(|kind| family(kind) == Asks::Draws)
}

fn vulkan_format(format: u64) -> String {
    let name = match format {
        9 => "r8",
        13 => "r8 uint",
        16 => "rg8",
        37 => "rgba8",
        38 => "rgba8 snorm",
        41 => "rgba8 uint",
        43 => "rgba8 srgb",
        44 => "bgra8",
        50 => "bgra8 srgb",
        64 => "rgb10a2",
        70 => "r16",
        74 => "r16 uint",
        76 => "r16f",
        77 => "rg16",
        81 => "rg16 uint",
        83 => "rg16f",
        91 => "rgba16",
        95 => "rgba16 uint",
        97 => "rgba16f",
        98 => "r32 uint",
        100 => "r32f",
        101 => "rg32 uint",
        103 => "rg32f",
        107 => "rgba32 uint",
        109 => "rgba32f",
        122 => "rg11b10f",
        123 => "rgb9e5",
        124 => "d16",
        125 => "d24",
        126 => "d32f",
        127 => "s8",
        128 => "d16 s8",
        129 => "d24s8",
        130 => "d32f s8",
        131..=146 => "block compressed",
        0 => return "no format".to_owned(),
        other => return format!("format {other}"),
    };
    name.to_owned()
}

pub fn dxgi_format(format: u64) -> String {
    let name = match format {
        2 => "rgba32f",
        10 => "rgba16f",
        11 => "rgba16",
        24 => "rgb10a2",
        26 => "rg11b10f",
        28 => "rgba8",
        29 => "rgba8 srgb",
        31 => "rgba8 snorm",
        34 => "rg16f",
        35 => "rg16",
        41 => "r32f",
        42 => "r32 uint",
        49 => "rg8",
        54 => "r16f",
        56 => "r16",
        57 => "r16 uint",
        61 => "r8",
        62 => "r8 uint",
        65 => "a8",
        87 => "bgra8",
        91 => "bgra8 srgb",
        19 | 20 => "d32f s8",
        39 | 40 => "d32f",
        44 | 45 => "d24s8",
        53 | 55 => "d16",
        118..=120 => "d16 s8",
        other => return format!("format {other}"),
    };
    name.to_owned()
}

const FLUSHES: [&str; 20] = [
    "shader code cache",
    "scalar cache",
    "vector cache",
    "l2 cache",
    "l2 written back",
    "l2 metadata",
    "color cache",
    "color metadata",
    "depth cache",
    "depth metadata",
    "front end waits for the micro engine",
    "vertex grouper",
    "streamout",
    "waits for vertex waves",
    "waits for pixel waves",
    "waits for compute waves",
    "waits for the whole pipeline",
    "waits for a memory copy",
    "counters start",
    "counters stop",
];

fn image(detail: u64) -> Option<String> {
    let (width, height) = (detail & facts::DETAIL_WIDTH, (detail >> facts::DETAIL_HEIGHT) & 0xffff);
    if width == 0 || height == 0 {
        return None;
    }
    let format = (detail >> facts::DETAIL_FORMAT) & facts::DETAIL_FORMAT_MASK;
    let layers = (detail >> facts::DETAIL_LAYERS) & facts::DETAIL_LAYERS_MASK;
    let levels = (detail >> facts::DETAIL_LEVELS) & facts::DETAIL_LEVELS_MASK;
    let mut text = format!("{width}x{height} {}", vulkan_format(format));
    if layers > 1 {
        text.push_str(&format!(" {layers} layers"));
    }
    if levels > 1 {
        text.push_str(&format!(" {levels} levels"));
    }
    Some(text)
}

fn bytes(detail: u64) -> Option<String> {
    (detail != 0).then(|| match detail {
        0..4096 => "under 4 KB",
        4096..65536 => "4 to 64 KB",
        65536..1_048_576 => "64 KB to 1 MB",
        _ => "1 MB and up",
    }
    .to_owned())
}

pub fn detail(kind: Option<Kind>, detail: u64) -> Option<String> {
    if detail == 0 {
        return None;
    }
    match kind? {
        Kind::ClearColor | Kind::ClearDepth | Kind::ClearAttachments | Kind::CopyImage | Kind::CopyBufferImage | Kind::CopyImageBuffer | Kind::Blit | Kind::Resolve => image(detail),
        Kind::CopyBuffer | Kind::Fill | Kind::Update => bytes(detail),
        Kind::Flush => {
            let names: Vec<&str> = FLUSHES.iter().enumerate().filter(|&(bit, _)| detail >> bit & 1 != 0).map(|(_, name)| *name).collect();
            (!names.is_empty()).then(|| names.join(", "))
        }
        _ => None,
    }
}

pub struct Causes<'a> {
    recording: &'a Recording,
    card: &'a Card,
    symbols: &'a Symbols,
    library: Vec<bool>,
    ours: super::Quick<u64, bool>,
    named: super::Quick<u64, bool>,
    asks: super::Quick<u32, Asks>,
}

impl<'a> Causes<'a> {
    pub fn new(recording: &'a Recording) -> Self {
        let (card, symbols) = (recording.card(), recording.symbols());
        let library = symbols.functions.iter().map(|(_, name)| name.contains("vk_thunk::wrappers::")).collect();
        let mut ours = super::Quick::default();
        let mut named = super::Quick::default();
        for &state in card.states.keys() {
            let shaders = card.programs_of(state);
            ours.insert(state, shaders.iter().any(|id| card.shaders.get(id).is_some_and(|shader| shader.name.starts_with("ours:"))));
            named.insert(state, !shaders.is_empty());
        }
        let asks = recording.edges.iter().map(|(&slot, edge)| (slot, asks(&edge.name))).collect();
        Self { recording, card, symbols, library, ours, named, asks }
    }

    pub fn told(&self) -> bool {
        self.card.origins
    }

    fn function(&self, command: &Command) -> Option<u32> {
        let frame = command.site()?;
        self.symbols.frame_function.get(frame as usize).copied().filter(|&function| function != u32::MAX)
    }

    pub fn owner(&self, command: &Command) -> Owner {
        if self.function(command).is_some_and(|function| self.library.get(function as usize).copied().unwrap_or(false)) {
            return Owner::Library;
        }
        if self.ours.get(&command.state).copied().unwrap_or(false) {
            return Owner::Ours;
        }
        let named = self.named.get(&command.state).copied().unwrap_or(false);
        let piped = self.card.states.get(&command.state).is_some_and(|(pipeline, _)| *pipeline != 0);
        if !self.told() || command.origin == 0 {
            return match (shaded(command.kind), named, piped) {
                (true, true, _) => Owner::Title,
                (true, false, true) => Owner::Library,
                _ => Owner::Unknown,
            };
        }
        if shaded(command.kind) {
            return Owner::Title;
        }
        let asked = command.entry().and_then(|slot| self.asks.get(&slot)).copied().unwrap_or(Asks::Nothing);
        match command.kind.map(family) {
            Some(wanted) if wanted != Asks::Nothing && wanted == asked => Owner::Title,
            _ => Owner::Ours,
        }
    }

    pub fn entry(&self, command: &Command) -> Option<String> {
        let slot = command.entry()?;
        let name = self.recording.edge(slot);
        Some(name.strip_prefix("d3d12x.").map(str::to_owned).unwrap_or(name))
    }

    pub fn site(&self, command: &Command) -> Option<String> {
        let frame = command.site()?;
        let function = self.function(command).map(|function| self.symbols.short(function));
        let line = self.recording.names.get(&(NAME_SITE, u64::from(frame)));
        match (line, function) {
            (Some(line), Some(function)) => Some(format!("{function} at {line}")),
            (Some(line), None) => Some(line.clone()),
            (None, Some(function)) => Some(function),
            (None, None) => None,
        }
    }

    pub fn what(&self, command: &Command) -> String {
        let kind = command.kind.map_or("?", |kind| kind.name());
        if shaded(command.kind) {
            return match self.card.programs_name(command.state) {
                Some(name) => name.strip_prefix("ours: ").map(str::to_owned).unwrap_or(name),
                None => kind.to_owned(),
            };
        }
        match detail(command.kind, command.detail) {
            Some(detail) => format!("{kind} · {detail}"),
            None => kind.to_owned(),
        }
    }

    pub fn why(&self, command: &Command) -> String {
        let mut parts = Vec::new();
        if let Some(entry) = self.entry(command) {
            parts.push(format!("under the title's {entry}"));
        } else if self.told() && command.origin != 0 {
            parts.push("under no call of the title's".to_owned());
        }
        if let Some(site) = self.site(command) {
            parts.push(format!("from {site}"));
        }
        parts.join(", ")
    }
}
