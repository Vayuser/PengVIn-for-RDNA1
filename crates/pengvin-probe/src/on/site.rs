use crate::SiteKind;

#[repr(C)]
pub struct Site {
    name: *const u8,
    name_len: u32,
    line: u32,
    file: *const u8,
    file_len: u32,
    kind: u32,
}

unsafe impl Sync for Site {}

const _: () = assert!(size_of::<Site>() == 32);

impl Site {
    pub const fn new(kind: SiteKind, name: &'static str, file: &'static str, line: u32) -> Self {
        Self {
            name: name.as_ptr(),
            name_len: name.len() as u32,
            line,
            file: file.as_ptr(),
            file_len: file.len() as u32,
            kind: kind as u32,
        }
    }

    pub fn name(&self) -> &'static str {
        unsafe { std::str::from_utf8_unchecked(std::slice::from_raw_parts(self.name, self.name_len as usize)) }
    }

    pub fn file(&self) -> &'static str {
        unsafe { std::str::from_utf8_unchecked(std::slice::from_raw_parts(self.file, self.file_len as usize)) }
    }

    pub fn line(&self) -> u32 {
        self.line
    }

    pub fn kind(&self) -> Option<SiteKind> {
        SiteKind::from_code(self.kind)
    }
}

unsafe extern "C" {
    static __start_pvprobe_sites: Site;
    static __stop_pvprobe_sites: Site;
}

#[used]
#[unsafe(link_section = "pvprobe_sites")]
static FIRST: Site = Site::new(SiteKind::Mark, "probe: attached", file!(), line!());

#[inline(always)]
fn start() -> *const Site {
    &raw const __start_pvprobe_sites
}

pub fn sites() -> &'static [Site] {
    let (start, stop) = (start(), &raw const __stop_pvprobe_sites);
    unsafe { std::slice::from_raw_parts(start, stop.offset_from(start) as usize) }
}

pub fn anchor() -> usize {
    start() as usize
}

#[inline(always)]
pub fn site_id(site: &'static Site) -> u32 {
    ((site as *const Site as usize - start() as usize) >> 5) as u32
}

