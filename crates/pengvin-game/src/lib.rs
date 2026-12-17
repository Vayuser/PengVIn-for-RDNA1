pub use rico::prompts;
pub mod hooks;
pub mod pager;

pub const RETAIL_BLAKE3: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

pub const RETAIL_KEY_PROMPTS: prompts::HookOffsets = prompts::HookOffsets {
    movie_address_builder: prompts::PointerOffset(0x62f_3388),
    string_assign: prompts::CodeOffset(0xeb_ba60),
};

#[derive(Debug, Clone, Copy)]
pub struct KnownBuild {
    pub label: &'static str,
    pub blake3: &'static str,
}

pub(crate) const KNOWN_BUILDS: &[KnownBuild] = &[];

pub fn identify(blake3_hex: &str) -> Option<&'static KnownBuild> {
    KNOWN_BUILDS
        .iter()
        .find(|b| b.blake3.eq_ignore_ascii_case(blake3_hex))
}
