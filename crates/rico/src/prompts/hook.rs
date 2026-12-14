
use std::cell::OnceCell;
use std::ffi::{CString, c_char, c_void};
use std::mem::offset_of;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{OnceLock, PoisonError};
use pengvin_probe::{Mutex, MutexGuard};

use crate::gfx;
use crate::image::{Image as LoadedImage, SlotError};

use super::{Glyph, HookOffsets, Refusal, art, font::Fonts, gamefont, key_caps_with_art};

const TEXT_BUFFER_BYTES: usize = 512;
/// The largest movie copied: the icon movie is 28 KB (Series 1.0.2.1), and
/// a larger one costs a copy and a parse on the loading thread for nothing.
const LARGEST_MOVIE_BYTES: usize = 256 << 10;
const MOST_DRAWN: usize = 8;
const MOST_STORED: usize = 64;
/// A UI runtime string is a pointer to a block, with flags in these bits
/// (seen in the strings the title passes, Series 1.0.2.1).
const STRING_FLAG_MASK: usize = 3;
/// Where the text starts in a string's block, after a size and a count
/// (seen there too).
const STRING_TEXT_OFFSET_BYTES: usize = 12;

#[repr(transparent)]
#[derive(Clone, Copy, Debug)]
struct UiString(usize);

/// The start of what the UI runtime passes to describe the movie it wants:
/// the kind of request and the movie's name. The parent's path follows, and
/// is not read.
#[repr(C)]
struct Location {
    kind: u32,
    name: UiString,
}

const _: () = assert!(offset_of!(Location, kind) == 0 && offset_of!(Location, name) == 8);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Request {
    /// Kind 0: the streaming store has just read the movie into memory.
    HandedOver,
    LoadedByAMovie,
}

impl TryFrom<u32> for Request {
    type Error = u32;

    fn try_from(kind: u32) -> Result<Self, u32> {
        match kind {
            0 => Ok(Self::HandedOver),
            3 => Ok(Self::LoadedByAMovie),
            other => Err(other),
        }
    }
}

type BuildAddress = unsafe extern "win64" fn(*mut c_void, *mut UiString, *const Location);
type AssignString = unsafe extern "win64" fn(*mut UiString, *const c_char);

struct Title {
    build_address: BuildAddress,
    assign_string: AssignString,
}

static TITLE: OnceLock<Title> = OnceLock::new();

static SERVED: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, Debug)]
enum Warning {
    Unreadable,
    NothingDrawn,
    TooManyMovies,
}

static WARNED: AtomicU8 = AtomicU8::new(0);

fn warn_once(warning: Warning) {
    let bit = 1 << warning as u8;
    if WARNED.fetch_or(bit, Ordering::Relaxed) & bit == 0 {
        tracing::warn!(
            ?warning,
            "prompts: the icon movie keeps its gamepad pictures"
        );
    }
}

struct Drawn {
    original: Box<[u8]>,
    redrawn: &'static [u8],
}

struct Stored {
    tag: String,
    address: usize,
    len: usize,
    redrawn: &'static [u8],
}

/// A redrawn movie is never freed: the title may read it for as long as it runs.
/// is never freed: the title may read it for as long as it runs.
struct Kept {
    drawn: Vec<Drawn>,
    refused: Vec<Box<[u8]>>,
    stored: Vec<Stored>,
}

/// Held only to look up or change an entry: never across a call into the
/// title, a redraw or a log line.
static KEPT: Mutex<Kept> = Mutex::new(Kept {
    drawn: Vec::new(),
    refused: Vec::new(),
    stored: Vec::new(),
});

fn kept() -> MutexGuard<'static, Kept> {
    KEPT.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Debug, thiserror::Error)]
pub enum Refused {
    #[error("the pointer does not lead to code of the image")]
    NotATitlePointer,
    #[error("the hook is already placed")]
    AlreadyPlaced,
    #[error(transparent)]
    Slot(#[from] SlotError),
}

const ICON_OF: usize = 0x1b4_e7c0;
const ICON_OF_HEAD: [u8; 15] = [
    0x41, 0x89, 0xc9, 0xb8, 0xff, 0xff, 0xff, 0xff, 0x41, 0x81, 0xe1, 0x00, 0xf0, 0x00, 0x00,
];
const ICON_INTO: usize = 0x22d_7000;
const ICON_INTO_HEAD: [u8; 18] = [
    0x56, 0x57, 0x48, 0x83, 0xec, 0x28, 0x89, 0xc8, 0x25, 0x00, 0xf0, 0x00, 0x00, 0x3d, 0x00, 0x30,
    0x00, 0x00,
];

extern "win64" fn icon_of(code: u32, a: u8, b: u8) -> i32 {
    super::icon_number_for(code, a, b)
}

unsafe extern "win64" fn icon_into(code: u32, a: u8, b: u8, list: usize) -> u8 {
    let number = super::icon_number_for(code, a, b);
    if number < 0 || list == 0 {
        return 0;
    }
    // SAFETY: the title's icon list, as its own function fills it.
    unsafe {
        let count = std::ptr::read_volatile((list + 0xf0) as *const i32);
        if !(0..6).contains(&count) {
            return 0;
        }
        std::ptr::write_volatile((list + 0xf0) as *mut i32, count + 1);
        let entry = list + 40 * count as usize;
        std::ptr::write_volatile(entry as *mut i32, number);
        std::ptr::write_volatile((entry + 4) as *mut u8, 0);
        std::ptr::write_volatile((entry + 0x24) as *mut u16, 0);
    }
    1
}

unsafe fn replace_function(at: usize, head: &[u8], to: usize) -> bool {
    // SAFETY: inside the mapped image; checked before it is changed.
    unsafe {
        if std::slice::from_raw_parts(at as *const u8, head.len()) != head {
            return false;
        }
        let mut jump = [0xffu8, 0x25, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        jump[6..].copy_from_slice(&(to as u64).to_le_bytes());
        pengvin_linux::mem::patch(at, jump.len(), |bytes| bytes.copy_from_slice(&jump)).is_ok()
    }
}

/// # Safety
///
/// `image` is the mapped and bound image of the build `offsets` belong to,
/// and no title thread runs yet.
pub unsafe fn install(image: &LoadedImage, offsets: HookOffsets) -> Result<(), Refused> {
    // SAFETY: the title's two icon functions, checked by their first bytes.
    unsafe {
        let of = replace_function(
            image.base() + ICON_OF,
            &ICON_OF_HEAD,
            icon_of as *const () as usize,
        );
        let into = replace_function(
            image.base() + ICON_INTO,
            &ICON_INTO_HEAD,
            icon_into as *const () as usize,
        );
        tracing::info!(of, into, "prompts: icon functions give key caps by binding");
        let makers = super::action::install(image.base());
        tracing::info!(makers, "prompts: the icon-list maker tells which action each picture asked is for");
        let classes = super::classes::install(image.base());
        tracing::info!(
            classes,
            "prompts: icon classes fetched by name can be answered with another picture"
        );
    }
    let assign_string = image.code_address(offsets.string_assign.0)?;
    let slot = offsets.movie_address_builder.0;
    // SAFETY: no title thread runs, per the caller.
    let build_address = unsafe { image.read_pointer(slot) }?;
    let builder_offset = build_address
        .checked_sub(image.base())
        .and_then(|offset| u32::try_from(offset).ok())
        .ok_or(Refused::NotATitlePointer)?;
    if image.code_address(builder_offset).is_err() {
        return Err(Refused::NotATitlePointer);
    }
    // SAFETY: both addresses are code of the build the offsets belong to,
    // checked to lie in its code sections, and the types are those
    // functions' arguments.
    let title = unsafe {
        Title {
            build_address: std::mem::transmute::<usize, BuildAddress>(build_address),
            assign_string: std::mem::transmute::<usize, AssignString>(assign_string),
        }
    };
    TITLE.set(title).ok().ok_or(Refused::AlreadyPlaced)?;
    let hook: BuildAddress = movie_address;
    // SAFETY: no title thread runs, per the caller.
    unsafe { image.write_pointer(slot, hook as usize) }?;
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
struct InMemory<'a> {
    address: usize,
    len: usize,
    tag: &'a str,
}

impl<'a> InMemory<'a> {
    fn parse(text: &'a str) -> Option<Self> {
        let (fields, tag) = text.strip_prefix("memory:$")?.split_once(':')?;
        let mut fields = fields.split(',');
        let address = usize::from_str_radix(fields.next()?, 16).ok()?;
        let len: usize = fields.next()?.parse().ok()?;
        (address != 0 && (gfx::HEADER_BYTES..=LARGEST_MOVIE_BYTES).contains(&len)).then_some(Self {
            address,
            len,
            tag,
        })
    }
}

fn address_text(movie: &[u8], name: &str) -> Option<CString> {
    CString::new(format!(
        "memory:${:016X},{},0:pengvin:{name}",
        movie.as_ptr().addr(),
        movie.len()
    ))
    .ok()
}

struct UiText {
    bytes: [u8; TEXT_BUFFER_BYTES],
    len: usize,
}

impl UiText {
    fn as_str(&self) -> &str {
        self.bytes
            .get(..self.len)
            .and_then(|text| std::str::from_utf8(text).ok())
            .unwrap_or_default()
    }

    /// # Safety
    ///
    /// `string` is a live UI runtime string that no other thread changes.
    unsafe fn read(string: UiString) -> Option<Self> {
        let block = string.0 & !STRING_FLAG_MASK;
        if block == 0 {
            return None;
        }
        let from = block.checked_add(STRING_TEXT_OFFSET_BYTES)? as *const u8;
        let mut text = Self {
            bytes: [0; TEXT_BUFFER_BYTES],
            len: 0,
        };
        for at in 0..TEXT_BUFFER_BYTES {
            // SAFETY: the text ends in a NUL, and the read stops at it.
            let byte = unsafe { from.add(at).read() };
            if byte == 0 {
                text.len = at;
                let valid = std::str::from_utf8(text.bytes.get(..at)?).is_ok();
                return (valid && at > 0).then_some(text);
            }
            *text.bytes.get_mut(at)? = byte;
        }
        None
    }
}

/// # Safety
///
/// `memory` names bytes the title holds readable for this call.
unsafe fn copy_of(memory: &InMemory) -> Option<Box<[u8]>> {
    let from = memory.address as *const u8;
    // SAFETY: the first bytes of the ones the title names; `InMemory`
    // names at least a header's worth.
    let header = unsafe { from.cast::<[u8; gfx::HEADER_BYTES]>().read_unaligned() };
    if !gfx::names_movie(&header, memory.len) {
        return None;
    }
    let mut copy = Vec::with_capacity(memory.len);
    // SAFETY: the title names these bytes readable, and the copy has room for them; copied raw,
    // not borrowed, since only readability is promised, and the store reuses its buffer.
    unsafe {
        from.copy_to_nonoverlapping(copy.as_mut_ptr(), memory.len);
        copy.set_len(memory.len);
    }
    Some(copy.into_boxed_slice())
}

fn redrawn(original: Box<[u8]>) -> Option<&'static [u8]> {
    let drawn_before = |kept: &Kept| {
        kept.drawn
            .iter()
            .find(|drawn| drawn.original == original)
            .map(|drawn| drawn.redrawn)
    };
    {
        let kept = kept();
        if let Some(redrawn) = drawn_before(&kept) {
            return Some(redrawn);
        }
        if kept.refused.contains(&original) {
            return None;
        }
        if kept.drawn.len() >= MOST_DRAWN {
            drop(kept);
            warn_once(Warning::TooManyMovies);
            return None;
        }
    }
    let fonts = OnceCell::new();
    let glyph = |character| fonts.get_or_init(Fonts::open).glyph(character);
    let text = KeyCapText {
        host: &glyph,
        host_cap: OnceCell::new(),
    };
    let result = key_caps_with_art(&original, &glyph, &text);
    let warning = match result {
        Ok(drawn) => {
            let drawn = drawn.into_boxed_slice();
            let mut kept = kept();
            if let Some(redrawn) = drawn_before(&kept) {
                return Some(redrawn);
            }
            let redrawn: &'static [u8] = Box::leak(drawn);
            kept.drawn.push(Drawn { original, redrawn });
            drop(kept);
            tracing::info!(
                bytes = redrawn.len(),
                "prompts: key caps drawn into the icon movie"
            );
            return Some(redrawn);
        }
        Err(Refusal::NotIconMovie) => return None,
        Err(Refusal::Unreadable) => Warning::Unreadable,
        Err(Refusal::NothingDrawn) => Warning::NothingDrawn,
    };
    let mut kept = kept();
    if kept.refused.len() < MOST_DRAWN && !kept.refused.contains(&original) {
        kept.refused.push(original);
    }
    drop(kept);
    warn_once(warning);
    None
}

struct KeyCapText<'a> {
    host: &'a dyn Fn(char) -> Option<Glyph>,
    host_cap: OnceCell<Option<f64>>,
}

impl art::TextFonts for KeyCapText<'_> {
    fn outline(&self, face: art::Face, character: char) -> Option<art::Outline> {
        if let Some(fonts) = gamefont::get() {
            return fonts.outline(face, character);
        }
        let cap = (*self.host_cap.get_or_init(|| {
            let h = (self.host)('H')?;
            let top = h
                .contours
                .iter()
                .flat_map(|c| c.points().map(|[_, y]| y).collect::<Vec<_>>())
                .fold(0.0, f64::max);
            (top > 0.0).then_some(top)
        }))?;
        if character == ' ' {
            return Some(art::Outline {
                contours: Vec::new(),
                advance: 0.28 / cap,
            });
        }
        let glyph = (self.host)(character)?;
        Some(art::Outline {
            contours: glyph
                .contours
                .iter()
                .map(|c| c.map(|[x, y]| [x / cap, -y / cap]))
                .collect(),
            advance: glyph.advance_ems / cap,
        })
    }
}

/// The largest movie read for fonts (the font library is 0.9 MB, Series 1.0.2.1).
const LARGEST_FONT_MOVIE_BYTES: usize = 16 << 20;

/// # Safety
///
/// `answer` names bytes the title holds readable for this call.
unsafe fn take_fonts(answer: &str) {
    if gamefont::get().is_some() {
        return;
    }
    let Some((fields, _)) = answer
        .strip_prefix("memory:$")
        .and_then(|rest| rest.split_once(':'))
    else {
        return;
    };
    let mut fields = fields.split(',');
    let (Some(Ok(address)), Some(Ok(len))) = (
        fields.next().map(|a| usize::from_str_radix(a, 16)),
        fields.next().map(str::parse::<usize>),
    ) else {
        return;
    };
    if address == 0 || !(LARGEST_MOVIE_BYTES < len && len <= LARGEST_FONT_MOVIE_BYTES) {
        return;
    }
    // SAFETY: the store has just read the movie into the `len` bytes it names.
    let bytes = unsafe { std::slice::from_raw_parts(address as *const u8, len) };
    if gfx::names_movie(bytes.first_chunk().expect("len > header"), len) {
        gamefont::take(bytes);
    }
}

/// # Safety
///
/// `memory` names bytes the title holds readable for this call.
unsafe fn keep(memory: &InMemory) {
    // SAFETY: forwarded from the caller.
    let redrawn = unsafe { copy_of(memory) }.and_then(redrawn);
    let mut kept = kept();
    kept.stored.retain(|stored| stored.tag != memory.tag);
    let Some(redrawn) = redrawn else {
        return;
    };
    if kept.stored.len() >= MOST_STORED {
        kept.stored.remove(0);
    }
    kept.stored.push(Stored {
        tag: memory.tag.to_owned(),
        address: memory.address,
        len: memory.len,
        redrawn,
    });
}

fn served(memory: &InMemory) -> Option<&'static [u8]> {
    kept()
        .stored
        .iter()
        .find(|stored| {
            stored.tag == memory.tag && stored.address == memory.address && stored.len == memory.len
        })
        .map(|stored| stored.redrawn)
}

fn serve(title: &Title, out: *mut UiString, name: UiString, memory: &InMemory) {
    let Some(movie) = served(memory) else {
        return;
    };
    // SAFETY: the name in the caller's record, owned by the caller.
    let Some(text) =
        unsafe { UiText::read(name) }.and_then(|name| address_text(movie, name.as_str()))
    else {
        return;
    };
    // SAFETY: the title's own string assignment on the answer string, the
    // way the title's function has just assigned it; the text is copied.
    unsafe { (title.assign_string)(out, text.as_ptr()) };
    if !SERVED.swap(true, Ordering::Relaxed) {
        tracing::info!("prompts: the title loads the icon movie with key caps");
    }
}

/// The UI runtime calls it from any thread that loads a movie. It takes the
/// [`KEPT`] lock to look up or change an entry, and redraws a movie the
/// store hands over outside it.
extern "win64" fn movie_address(this: *mut c_void, out: *mut UiString, location: *const Location) {
    let Some(title) = TITLE.get() else {
        return;
    };
    // SAFETY: the title's own function with the title's own arguments.
    unsafe { (title.build_address)(this, out, location) };
    if out.is_null() || location.is_null() {
        return;
    }
    // SAFETY: the caller's record and its answer string, which the caller
    // owns for this call.
    let (Location { kind, name }, answer) =
        unsafe { (location.read_unaligned(), out.read_unaligned()) };
    let Ok(request) = Request::try_from(kind) else {
        return;
    };
    // SAFETY: the answer the title has just assigned, owned by the caller.
    let Some(answer) = (unsafe { UiText::read(answer) }) else {
        return;
    };
    if request == Request::HandedOver {
        // SAFETY: the store has just read the movie into the bytes the answer names.
        unsafe { take_fonts(answer.as_str()) };
    }
    let Some(memory) = InMemory::parse(answer.as_str()) else {
        return;
    };
    match request {
        // SAFETY: the store has just read the movie into the bytes it names.
        Request::HandedOver => unsafe { keep(&memory) },
        Request::LoadedByAMovie => serve(title, out, name, &memory),
    }
}

#[cfg(test)]
mod tests {
    use super::icon_into;

    /// Calls `f` as the title does, with the win64 convention: `args` in rcx, rdx, r8 and r9,
    /// 32 bytes of home space, and rsi, rdi and xmm6 holding values the title keeps across the
    /// call. Gives back rax and what rsi, rdi and xmm6 hold after it.
    fn call_as_the_title(f: usize, args: [u64; 4]) -> (u64, u64, u64, [u64; 2]) {
        use std::arch::x86_64::{__m128i, _mm_set_epi64x, _mm_storeu_si128};
        let (mut rsi, mut rdi) = (0x5151_5151_5151_5151u64, 0xd1d1_d1d1_d1d1_d1d1u64);
        // SAFETY: SSE2 is part of the x86_64 baseline, so the intrinsic is available.
        let mut xmm6: __m128i = unsafe { _mm_set_epi64x(0x6666_0000_6666_0001, 0x6666_0002_6666_0003) };
        let rax: u64;
        // SAFETY: `f` is a win64 function of up to four integer arguments (the one caller passes
        // `icon_into` and a 0x100-byte list); asm! enters call-aligned and 0x20 keeps it so.
        unsafe {
            std::arch::asm!(
                "sub rsp, 0x20",
                "call {f}",
                "add rsp, 0x20",
                f = in(reg) f,
                in("rcx") args[0], in("rdx") args[1], in("r8") args[2], in("r9") args[3],
                inout("rsi") rsi, inout("rdi") rdi, inout("xmm6") xmm6,
                lateout("rax") rax,
                clobber_abi("win64"),
            );
        }
        let mut kept = [0u64; 2];
        // SAFETY: `kept` is 16 writable bytes; the store is unaligned; SSE2 is x86_64 baseline.
        unsafe { _mm_storeu_si128(kept.as_mut_ptr().cast(), xmm6) };
        (rax, rsi, rdi, kept)
    }

    #[test]
    fn the_icon_hook_takes_the_titles_arguments_and_keeps_its_registers() {
        let code = (0..0x1_0000u32)
            .find(|&code| super::super::icon_number_for(code, 0, 0) >= 0)
            .expect("a source code with an icon");
        let number = super::super::icon_number_for(code, 0, 0);
        let mut list = [0u8; 0x100];
        let (rax, rsi, rdi, xmm6) = call_as_the_title(
            icon_into as *const () as usize,
            [u64::from(code), 0, 0, list.as_mut_ptr() as u64],
        );
        assert_eq!(rax as u8, 1, "an icon was added");
        assert_eq!(i32::from_le_bytes(list[0xf0..0xf4].try_into().unwrap()), 1, "the list's count");
        assert_eq!(i32::from_le_bytes(list[..4].try_into().unwrap()), number, "the icon of the code passed in rcx");
        assert_eq!((rsi, rdi), (0x5151_5151_5151_5151, 0xd1d1_d1d1_d1d1_d1d1), "rsi and rdi kept");
        assert_eq!(xmm6, [0x6666_0002_6666_0003, 0x6666_0000_6666_0001], "xmm6 kept");
    }
}
