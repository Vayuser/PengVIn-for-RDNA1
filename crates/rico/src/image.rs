
use std::ops::Range;

#[derive(Debug, Clone)]
pub struct Section {
    pub rva: Range<u32>,
    pub code: bool,
}

#[derive(Debug, Clone)]
pub struct Image {
    base: usize,
    size: u32,
    sections: Vec<Section>,
}

#[derive(Debug, thiserror::Error)]
pub enum SlotError {
    #[error("{rva:#x} is outside the image")]
    OutsideImage { rva: u32 },
    #[error("the pointer slot at {rva:#x} is not 8-byte aligned")]
    Misaligned { rva: u32 },
    #[error("the pointer slot at {rva:#x} is not in a data section")]
    NotData { rva: u32 },
    #[error("{rva:#x} is not in a code section")]
    NotCode { rva: u32 },
    #[error("the page of the slot at {rva:#x} could not be made writable: {error}")]
    Unwritable { rva: u32, error: std::io::Error },
}

impl Image {
    pub fn new(base: usize, size: u32, sections: Vec<Section>) -> Self {
        Self {
            base,
            size,
            sections,
        }
    }

    /// # Safety
    /// `base` is a mapped PE image with its headers.
    pub unsafe fn from_headers(base: usize) -> Option<Self> {
        // SAFETY: per the caller `base` is a loaded PE image, so its DOS, NT and section headers
        // read here are mapped; unaligned reads, and the magic checks stop at a non-PE base.
        unsafe {
            let read16 = |at: usize| std::ptr::read_unaligned(at as *const u16);
            let read32 = |at: usize| std::ptr::read_unaligned(at as *const u32);
            if read16(base) != 0x5a4d {
                return None;
            }
            let nt = base + read32(base + 0x3c) as usize;
            if read32(nt) != 0x4550 {
                return None;
            }
            let count = usize::from(read16(nt + 6));
            let optional = nt + 24;
            let optional_size = usize::from(read16(nt + 20));
            let size = read32(optional + 56);
            let table = optional + optional_size;
            let sections = (0..count.min(96))
                .map(|i| {
                    let s = table + 40 * i;
                    let (vsize, rva, chars) = (read32(s + 8), read32(s + 12), read32(s + 36));
                    Section {
                        rva: rva..rva.saturating_add(vsize),
                        code: chars & 0x2000_0000 != 0,
                    }
                })
                .collect();
            Some(Self {
                base,
                size,
                sections,
            })
        }
    }

    pub fn base(&self) -> usize {
        self.base
    }

    fn in_code(&self, rva: u32, len: u32) -> Option<bool> {
        let end = rva.checked_add(len)?;
        self.sections
            .iter()
            .find(|s| rva >= s.rva.start && end <= s.rva.end)
            .map(|s| s.code)
    }

    fn pointer_slot(&self, rva: u32) -> Result<*mut usize, SlotError> {
        if !rva.checked_add(8).is_some_and(|end| end <= self.size) {
            return Err(SlotError::OutsideImage { rva });
        }
        if !rva.is_multiple_of(8) {
            return Err(SlotError::Misaligned { rva });
        }
        if self.in_code(rva, 8) != Some(false) {
            return Err(SlotError::NotData { rva });
        }
        Ok((self.base + rva as usize) as *mut usize)
    }

    pub fn code_address(&self, rva: u32) -> Result<usize, SlotError> {
        if rva >= self.size {
            return Err(SlotError::OutsideImage { rva });
        }
        if self.in_code(rva, 1) != Some(true) {
            return Err(SlotError::NotCode { rva });
        }
        Ok(self.base + rva as usize)
    }

    /// # Safety
    /// The slot's page is readable and no title thread writes it.
    pub unsafe fn read_pointer(&self, rva: u32) -> Result<usize, SlotError> {
        let slot = self.pointer_slot(rva)?;
        // SAFETY: an aligned slot inside the image, per `pointer_slot` and the caller.
        Ok(unsafe { slot.read_volatile() })
    }

    /// # Safety
    /// No title thread uses the slot while it is written.
    pub unsafe fn write_pointer(&self, rva: u32, pointer: usize) -> Result<(), SlotError> {
        let slot = self.pointer_slot(rva)?;
        let bytes = pointer.to_ne_bytes();
        // SAFETY: the slot is inside the mapped image (checked); its protection is restored.
        unsafe { pengvin_linux::mem::patch(slot as usize, bytes.len(), |dst| dst.copy_from_slice(&bytes)) }
            .map_err(|error| SlotError::Unwritable { rva, error })
    }
}
