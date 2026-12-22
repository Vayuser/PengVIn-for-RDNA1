// SPDX-License-Identifier: GPL-3.0-or-later
// Title 1.0.2.1 contracts ported from RadioTrial.cpp, VehiclePosition.h and PauseSignal.h.
use crate::{
    Services,
    backend::{self, *},
};
use pengvin_mod::Install;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
pub static HOOK_GATE: AtomicU64 = AtomicU64::new(0);
static CURRENT_STATION: AtomicU32 = AtomicU32::new(u32::MAX);
pub(crate) fn current_station_index() -> u32 {
    CURRENT_STATION.load(Ordering::Acquire)
}
pub(crate) fn set_current_station_index(index: u32) {
    CURRENT_STATION.store(index, Ordering::Release);
}
pub const WKTT_KEY: u32 = 0x8aa15692;
pub const STATION_KEY: u32 = 0x53504f54; // private Spotify label and station identity
const STOCK_COUNT: usize = 141;
const STOCK_UNLOCKED: usize = 22;
pub(crate) const MAX_SLOTS: usize = 256;
pub(crate) const OFF_INDEX: u32 = 255;
const MANAGER: usize = 0xab5cdf8;
const NAMES: [&str; 13] = [
    "AUDIO::GET_NUM_UNLOCKED_RADIO_STATIONS",
    "AUDIO::GET_PLAYER_RADIO_STATION_INDEX",
    "AUDIO::GET_RADIO_STATION_NAME",
    "AUDIO::IS_RADIO_RETUNING",
    "PLAYER::PLAYER_PED_ID",
    "PED::IS_PED_SITTING_IN_ANY_VEHICLE",
    "PED::GET_VEHICLE_PED_IS_USING",
    "ENTITY::DOES_ENTITY_EXIST",
    "ENTITY::GET_ENTITY_COORDS",
    "AUDIO::DOES_PLAYER_VEH_HAVE_RADIO",
    "PED::IS_PED_ON_FOOT",
    "AUDIO::_GET_LOCAL_PLAYER_RADIO_IS_ON",
    "AUDIO::_IS_ANY_SPEECH_OR_CONVERSATION_PLAYING",
];
pub struct Title {
    natives: [u64; 13],
    cinematic: u64,
    vehicle: crate::receiver::Vehicle,
    pub station: usize,
    base_count: usize,
    base_unlocked: usize,
    original: Vec<u8>,
    published: Vec<u8>,
    pub manager: usize,
    personal: usize,
}
impl Drop for Title {
    fn drop(&mut self) {
        unsafe { sr_personal_destroy(self.personal as *mut _) };
    }
}
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct StationIdentity {
    pub(crate) unlocked: usize,
    pub(crate) rank: usize,
    pub(crate) selected: Option<usize>,
}
pub(crate) fn station_identity(s: &Services) -> Option<StationIdentity> {
    let manager = s.ptr(s.host.base + MANAGER)?;
    let total = s.u32(manager + 0x840)? as usize;
    let unlocked = s.u32(manager + 0x964)? as usize;
    if unlocked == 0
        || unlocked > OFF_INDEX as usize
        || unlocked > total
        || total > MAX_SLOTS
    {
        return None;
    }
    let selected_index = current_station_index();
    let selected_order = if selected_index != OFF_INDEX && (selected_index as usize) < unlocked {
        let station = s.ptr(manager + 0x40 + selected_index as usize * 8)?;
        let data = s.ptr(station + 0x360)?;
        (s.u8(data)? == 0x10).then_some(s.u32(data + 12)?)
    } else {
        None
    };
    let mut ours = None;
    let mut orders = Vec::with_capacity(unlocked);
    for i in 0..unlocked {
        let station = s.ptr(manager + 0x40 + i * 8)?;
        let data = s.ptr(station + 0x360)?;
        if s.u8(data)? != 0x10 {
            return None;
        }
        let key = s.u32(data + 8)?;
        let order = s.u32(data + 12)?;
        if key == STATION_KEY && ours.replace(order).is_some() {
            return None;
        }
        orders.push(order);
    }
    let our_order = ours?;
    let mut unique = orders.clone();
    unique.sort_unstable();
    unique.dedup();
    if unique.len() != orders.len() {
        return None;
    }
    let rank = orders.iter().filter(|&&order| order < our_order).count();
    let selected = selected_order
        .filter(|order| orders.contains(order))
        .map(|order| orders.iter().filter(|&&o| o < order).count());
    (rank < unlocked).then_some(StationIdentity {
        unlocked,
        rank,
        selected,
    })
}
pub(crate) fn valid_station_index(index: u32, unlocked: usize, total: usize) -> bool {
    unlocked <= OFF_INDEX as usize
        && unlocked <= total
        && total <= MAX_SLOTS
        && index != OFF_INDEX
        && (index as usize) < total
}
impl Services {
    pub fn bytes(&self, address: usize, out: &mut [u8]) -> Option<()> {
        self.host.read(address, out).then_some(())
    }
    pub fn u8(&self, a: usize) -> Option<u8> {
        let mut b = [0; 1];
        self.bytes(a, &mut b)?;
        Some(b[0])
    }
    pub fn u16(&self, a: usize) -> Option<u16> {
        let mut b = [0; 2];
        self.bytes(a, &mut b)?;
        Some(u16::from_le_bytes(b))
    }
    pub fn u32(&self, a: usize) -> Option<u32> {
        let mut b = [0; 4];
        self.bytes(a, &mut b)?;
        Some(u32::from_le_bytes(b))
    }
    pub fn u64(&self, a: usize) -> Option<u64> {
        let mut b = [0; 8];
        self.bytes(a, &mut b)?;
        Some(u64::from_le_bytes(b))
    }
    pub fn ptr(&self, a: usize) -> Option<usize> {
        self.u64(a).map(|v| v as usize).filter(|v| *v != 0)
    }
    pub fn matches(&self, rva: usize, expected: &[u8]) -> bool {
        if rva
            .checked_add(expected.len())
            .is_none_or(|end| end > self.host.image_size as usize)
        {
            return false;
        }
        let mut actual = vec![0; expected.len()];
        self.host.read(self.host.base + rva, &mut actual) && actual == expected
    }
    pub fn call(&self, rva: usize, args: &[u64]) -> Option<u64> {
        let mut result = 0;
        let mut signal = 0;
        unsafe {
            (self.memory.call_win64)(
                self.host.base + rva,
                args.as_ptr(),
                args.len(),
                &mut result,
                &mut signal,
            )
        }
        .then_some(result)
    }
    pub fn write(&self, address: usize, bytes: &[u8]) -> Option<()> {
        unsafe { (self.memory.write)(address, bytes.as_ptr(), bytes.len()) }.then_some(())
    }
    pub fn native(&self, hash: u64, args: &[u64]) -> Option<[u64; 4]> {
        let mut result = [0; 4];
        unsafe { (self.invoke)(hash, args.as_ptr(), args.len(), result.as_mut_ptr()) }
            .then_some(result)
    }
    fn lock(&self) -> Option<RadioLock<'_>> {
        self.call(0x4b40, &[(self.host.base + 0xaad44e0) as u64])?;
        Some(RadioLock(self))
    }
    // Stock radio calls 0x53a58c0 with category 1 (0x317c8e and 0x50e59b8).
    // Its settings callback at 0x57f9a20 publishes the 0..10 radio and master
    // sliders here. Mirror the native category * 0.01 * master calculation;
    // these cached values already reflect applied game settings.
    pub fn radio_volume(&self) -> Option<f32> {
        let radio = self.u32(self.host.base + 0x9f15e98)?;
        let master = self.u32(self.host.base + 0x9f15eac)?;
        if radio > 10 || master > 10 {
            return None;
        }
        Some((radio as f32 * 0.01) * master as f32)
    }
    // Guarded reads only: also used by the pause monitor when script ticks stop.
    pub fn paused(&self) -> Option<bool> {
        let manager = self.ptr(self.host.base + 0x999abd8)?;
        let table = self.ptr(manager + 0x20)?;
        let count = self.u16(manager + 0x28)? as usize;
        if count == 0 || count > 1024 {
            return None;
        }
        let mut paused = false;
        for key in [0x8646b488, 0x01c46ad2] {
            let (mut first, mut end) = (0, count);
            while first < end {
                let mid = first + (end - first) / 2;
                if self.u32(table + mid * 16)? < key {
                    first = mid + 1
                } else {
                    end = mid
                }
            }
            if first == count || self.u32(table + first * 16)? != key {
                continue;
            }
            let app = self.ptr(table + first * 16 + 8)?;
            let vtable = self.ptr(app)?;
            if self.ptr(vtable + 0x28)? != self.host.base + 0x4df8430 {
                return None;
            }
            paused |= self.u8(app + 0x3a)? >= 2;
        }
        if self.ptr(manager + 0x20)? != table || self.u16(manager + 0x28)? as usize != count {
            return None;
        }
        Some(paused)
    }
}
struct RadioLock<'a>(&'a Services);
impl Drop for RadioLock<'_> {
    fn drop(&mut self) {
        if self
            .0
            .call(0x4d9dab0, &[(self.0.host.base + 0xaad44e0) as u64])
            .is_none()
        {
            self.0.host.log("Spotify Radio: title lock release failed");
        }
    }
}
// Every private function and field contract is checked before staging changes.
pub const SIGNATURES: &[(usize, &[u8])] = &[
    // Native radio category, applied slider storage and scaling.
    (
        0x53a58c0,
        &[
            0x89, 0xc8, 0x48, 0x8d, 0x15, 0xcb, 0x05, 0xb7, 0x04, 0x8b, 0x04, 0x82, 0xc4, 0xe1,
            0xfa, 0x2a, 0xc0, 0xc5, 0xfa, 0x59, 0x05, 0x07, 0x61, 0xdb, 0x00, 0x8b, 0x05, 0xcd,
            0x05, 0xb7, 0x04, 0xc4, 0xe1, 0xf2, 0x2a, 0xc8, 0xc5, 0xfa, 0x59, 0xc1, 0xc3,
        ],
    ),
    (0x615b9e0, &[0x0b, 0xd7, 0x23, 0x3c]),
    (
        0x57f9a25,
        &[
            0x8b, 0x42, 0x34, 0x48, 0x89, 0xd6, 0x89, 0x05, 0x63, 0xc4, 0x71, 0x04, 0xc4, 0xe3,
            0x79, 0x04, 0x42, 0x38, 0x27, 0xc5, 0xf8, 0x11, 0x05, 0x58, 0xc4, 0x71, 0x04, 0x8b,
            0x42, 0x30, 0x89, 0x05, 0x63, 0xc4, 0x71, 0x04,
        ],
    ),
    (
        0x317c8e,
        &[0xb9, 0x01, 0x00, 0x00, 0x00, 0xe8, 0x28, 0xdc, 0x08, 0x05],
    ),
    (
        0x4c08390,
        &[
            0x48, 0x8b, 0x05, 0x61, 0x4a, 0xf5, 0x05, 0x8b, 0x80, 0x64, 0x09, 0, 0, 0xc3,
        ],
    ),
    (
        0x5335960,
        &[
            0x39, 0x91, 0x40, 0x08, 0, 0, 0x76, 0x08, 0x89, 0xd0, 0x48, 0x8b, 0x44, 0xc1, 0x40,
            0xc3, 0x31, 0xc0, 0xc3,
        ],
    ),
    (
        0x4f97130,
        &[0xba, 0x10, 0, 0, 0, 0xe9, 0x36, 0x50, 0xe0, 0xff],
    ),
    (
        0x1984410,
        &[
            0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x38, 0xc5, 0xf8, 0x29, 0x74, 0x24,
            0x20, 0x48, 0x89, 0xd7, 0x48, 0x89, 0xce, 0xe8,
        ],
    ),
    (
        0x242ecb0,
        &[
            0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x81, 0xec, 0x80, 0,
            0, 0, 0xc5, 0xf9, 0x7f, 0x7c, 0x24, 0x70, 0xc5,
        ],
    ),
    (
        0x19843c9,
        &[
            0x48, 0x63, 0x87, 0x40, 0x08, 0, 0, 0x8d, 0x48, 0x01, 0x89, 0x8f, 0x40, 0x08, 0, 0,
            0x4c, 0x89, 0x64, 0xc7, 0x40,
        ],
    ),
    (
        0x4b40,
        &[
            0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x28, 0x8b, 0x69,
            0x1c, 0x48,
        ],
    ),
    (
        0x4d9dab0,
        &[
            0x48, 0x8b, 0x01, 0xff, 0x49, 0x10, 0x75, 0x2a, 0x49, 0xb8, 0, 0, 0, 0, 0xff, 0xff,
        ],
    ),
    (
        0x350170,
        &[0x56, 0x48, 0x83, 0xec, 0x20, 0xe8, 0x56, 0x71, 0x0e, 0x00],
    ),
    (
        0x1be5130,
        &[
            0x0f, 0xb6, 0x41, 0x30, 0x49, 0x89, 0xc8, 0x83, 0xf8, 0x02, 0x75, 0x08,
        ],
    ),
    (0x4c083d2, &[0x8a, 0x80, 0xd7, 0x03, 0, 0]),
    (
        0x4c087fe,
        &[0x48, 0x8b, 0x80, 0xc0, 0x01, 0, 0, 0x48, 0x85, 0xc0],
    ),
    (
        0x55580,
        &[0xe8, 0x6b, 0xe0, 0x0c, 0x05, 0x84, 0xc0, 0x74, 0x38],
    ),
    (
        0x51235f0,
        &[
            0x56, 0x57, 0x48, 0x83, 0xec, 0x28, 0x48, 0x85, 0xc9, 0x74, 0x3f,
        ],
    ),
    (
        0x5123651,
        &[
            0x8b, 0x80, 0x00, 0x02, 0x00, 0x00, 0x85, 0xc0, 0x0f, 0x45, 0xf8,
        ],
    ),
    (
        0x520bd90,
        &[
            0xc5, 0xf9, 0x6f, 0x15, 0xd8, 0x11, 0xe2, 0x04, 0xc5, 0xfc, 0x10, 0x05, 0xb0, 0x11,
            0xe2, 0x04, 0xc5, 0xfc, 0x10, 0x1d, 0x98, 0x11, 0xe2, 0x04,
        ],
    ),
    (
        0x6e640,
        &[0x56, 0x66, 0x85, 0xd2, 0x74, 0x57, 0x0f, 0xb7, 0xd2],
    ),
    (0x4ec8b50, &[0x48, 0x8b, 0x05, 0x81, 0x20, 0xad, 0x04, 0xc3]),
    (0x4df8430, &[0x48, 0x8d, 0x41, 0x18, 0xc3]),
    (
        0x119a790,
        &[
            0x0f, 0xb7, 0x50, 0x28, 0x48, 0x8b, 0x48, 0x20, 0x41, 0xb8, 0x88, 0xb4, 0x46, 0x86,
        ],
    ),
    (
        0x119a7b6,
        &[
            0x0f, 0xb7, 0x50, 0x28, 0x48, 0x8b, 0x48, 0x20, 0x41, 0xb8, 0xd2, 0x6a, 0xc4, 0x01,
        ],
    ),
    (
        0x12ac20,
        &[
            0x48, 0x8b, 0x05, 0xb1, 0xff, 0x86, 0x09, 0x0f, 0xb7, 0x50, 0x28, 0x41, 0xb8, 0x9c,
            0x0e, 0x79, 0x2c, 0x48, 0x8b, 0x48, 0x20, 0xe9, 0x76, 0xdb, 0xfb, 0xff,
        ],
    ),
    (
        0xe87b0,
        &[0x56, 0x66, 0x85, 0xd2, 0x74, 0x57, 0x0f, 0xb7, 0xd2],
    ),
    (0x5229600, &[0x80, 0xf9, 0x02, 0x0f, 0x94, 0xc0, 0xc3]),
];
impl Title {
    pub fn validate(s: &Services) -> Option<Self> {
        if s.host.base == 0
            || s.host.timestamp != 1794606036
            || s.host.image_size != 0x0b06d000
            || SIGNATURES.iter().any(|(r, b)| !s.matches(*r, b))
            || !crate::metadata::validate(s)
            || !crate::station_label::validate(s)
        {
            return None;
        }
        let mut natives = [0; 13];
        for (slot, name) in natives.iter_mut().zip(NAMES) {
            *slot = unsafe { (s.resolve)(name.as_ptr(), name.len()) };
            if *slot == 0 || !s.natives.exists(*slot) {
                s.host.log(&format!("Spotify Radio: missing native {name}"));
                return None;
            }
        }
        let name = "CAMERA::IS_CINEMATIC_CAM_RENDERING";
        let cinematic = unsafe { (s.resolve)(name.as_ptr(), name.len()) };
        if cinematic == 0 || !s.natives.exists(cinematic) {
            return None;
        }
        let personal = unsafe { sr_personal_create() } as usize;
        if personal == 0 {
            return None;
        }
        Some(Self {
            natives,
            cinematic,
            vehicle: crate::receiver::Vehicle::default(),
            station: 0,
            base_count: 0,
            base_unlocked: 0,
            original: Vec::new(),
            published: Vec::new(),
            manager: 0,
            personal,
        })
    }
    pub fn stage(&self, s: &Services, install: &mut Install) -> bool {
        crate::metadata::stage(s, install) && crate::station_label::stage(s, install)
    }
    fn n(&self, s: &Services, i: usize, args: &[u64]) -> Option<[u64; 4]> {
        s.native(self.natives[i], args)
    }
    pub fn register(&mut self, s: &Services) -> Result<bool, &'static str> {
        let Some(manager) = s.ptr(s.host.base + MANAGER) else {
            return Ok(false);
        };
        if self.station != 0 {
            let Some(total) = s.u32(manager + 0x840).map(|v| v as usize) else {
                return Err("radio registry changed");
            };
            let Some(unlocked) = s.u32(manager + 0x964).map(|v| v as usize) else {
                return Err("radio registry changed");
            };
            return if manager == self.manager
                && self.base_count < MAX_SLOTS
                && self.base_unlocked <= self.base_count
                && unlocked >= self.base_unlocked + 1
                && total >= self.base_count + 1
                && unlocked <= OFF_INDEX as usize
                && unlocked <= total
                && total <= MAX_SLOTS
                && s.ptr(manager + 0x40 + self.base_unlocked * 8) == Some(self.station)
            {
                Ok(true)
            } else {
                Err("radio registry changed")
            };
        }
        let unlocked = match self.n(s, 0, &[]).map(|v| v[0] as usize) {
            Some(u) if u >= STOCK_UNLOCKED && u < OFF_INDEX as usize => u,
            Some(u) if u >= OFF_INDEX as usize || u >= MAX_SLOTS => {
                return Err("unsupported registry counts");
            }
            _ => return Ok(false),
        };
        // Existing broadcast indices stay unchanged. Wait only for a hidden
        // receiver, whose index will shift, rather than requiring radio OFF.
        let index = self.n(s, 1, &[]).ok_or("radio index unavailable")?[0];
        if index >= unlocked as u64 && index != OFF_INDEX as u64 {
            return Ok(false);
        }
        let _lock = s.lock().ok_or("radio lock unavailable")?;
        let total = s.u32(manager + 0x840).ok_or("unreadable total count")? as usize;
        if s.ptr(s.host.base + MANAGER) != Some(manager)
            || s.u32(manager + 0x964) != Some(unlocked as u32)
            || total < STOCK_COUNT
            || unlocked >= OFF_INDEX as usize
            || unlocked > total
            || total >= MAX_SLOTS
        {
            return Err("unsupported registry counts");
        }
        let table_bytes = (total + 1) * 8;
        let mut descriptor = None;
        let mut original = vec![0; table_bytes];
        s.bytes(manager + 0x40, &mut original)
            .ok_or("unreadable station table")?;
        let mut order = 0u32;
        for i in 0..total {
            let station = s.ptr(manager + 0x40 + i * 8).ok_or("unreadable station")?;
            let data = s.ptr(station + 0x360).ok_or("unreadable descriptor")?;
            let key = s.u32(data + 8).ok_or("unreadable station key")?;
            let flags = s.u32(data + 1).ok_or("unreadable flags")?;
            if s.u8(data) != Some(0x10)
                || (key == WKTT_KEY) != (i == 20)
                || key == STATION_KEY
                || (i < STOCK_UNLOCKED && flags & 0x3c != 0)
            {
                return Err("unsupported registry identity");
            }
            if i == 20 && s.u32(data + 12) != Some(22000) {
                return Err("unsupported station order");
            }
            if i < unlocked {
                order = order.max(s.u32(data + 12).ok_or("unreadable station order")?);
            }
            if key == 0xc774fde1 && flags & 0x3c == 0x10 && s.u32(data + 0x3c) == Some(0) {
                let mut d = Box::new([0; 80]);
                s.bytes(data, &mut *d).ok_or("unreadable template")?;
                d[1..5].copy_from_slice(&(flags & !0x3c).to_le_bytes());
                d[8..12].copy_from_slice(&STATION_KEY.to_le_bytes());
                descriptor = Some(d);
            }
        }
        let mut d = descriptor.ok_or("silent station template missing")?;
        d[12..16].copy_from_slice(
            &order
                .checked_add(1000)
                .ok_or("station order overflow")?
                .to_le_bytes(),
        );
        let station = s
            .call(0x4f97130, &[0x660])
            .filter(|v| *v != 0)
            .ok_or("station allocation failed")? as usize;
        // The title constructor retains the descriptor even on a later fault. Pin it now.
        let d = Box::leak(d);
        s.call(0x1984410, &[station as u64, d.as_ptr() as u64])
            .ok_or("station construction fault")?;
        s.call(0x242ecb0, &[station as u64])
            .ok_or("station initialization fault")?;
        let mut current = vec![0; table_bytes];
        s.bytes(manager + 0x40, &mut current)
            .ok_or("unreadable station table")?;
        if current != original {
            return Err("station changed during construction");
        }
        let mut published = original.clone();
        published.copy_within(
            unlocked * 8..total * 8,
            (unlocked + 1) * 8,
        );
        published[unlocked * 8..(unlocked + 1) * 8]
            .copy_from_slice(&(station as u64).to_le_bytes());
        if s.write(manager + 0x40, &published).is_none()
            || s.write(manager + 0x840, &((total + 1) as u32).to_le_bytes())
                .is_none()
            || s.write(
                manager + 0x964,
                &((unlocked + 1) as u32).to_le_bytes(),
            )
            .is_none()
        {
            // Restore the full original table, including its unused tail slot.
            let _ = s.write(manager + 0x40, &original);
            let _ = s.write(manager + 0x840, &(total as u32).to_le_bytes());
            let _ = s.write(manager + 0x964, &(unlocked as u32).to_le_bytes());
            return Err("station publication failed; original registry restored");
        }
        self.published = published;
        self.station = station;
        self.base_count = total;
        self.base_unlocked = unlocked;
        self.original = original;
        self.manager = manager;
        HOOK_GATE.store(1, Ordering::Release);
        s.host
            .log("Spotify Radio: Spotify station added; all 22 original stations retained");
        Ok(true)
    }
    pub fn restore(&self, s: &Services) {
        if self.station == 0 {
            return;
        }
        if let Some(_lock) = s.lock()
            && self.base_unlocked <= self.base_count
            && self.base_count < MAX_SLOTS
            && s.ptr(s.host.base + MANAGER) == Some(self.manager)
            && s.u32(self.manager + 0x840) == Some((self.base_count + 1) as u32)
            && s.u32(self.manager + 0x964) == Some((self.base_unlocked + 1) as u32)
        {
            let mut current = vec![0; self.original.len()];
            if s.bytes(self.manager + 0x40, &mut current).is_some() && current == self.published {
                let _ = s.write(self.manager + 0x40, &self.original);
                let _ = s.write(self.manager + 0x840, &(self.base_count as u32).to_le_bytes());
                let _ = s.write(self.manager + 0x964, &(self.base_unlocked as u32).to_le_bytes());
            }
        }
        // The title may retain station/descriptor references; title allocations remain title-owned.
    }
    fn coords(&self, s: &Services, entity: [u64; 2]) -> Option<Vec3> {
        let v = self.n(s, 8, &[entity[0], entity[1], 1])?;
        // Native Vector is packed f32 x,y,z,padding in the 4-cell result buffer.
        Some(Vec3 {
            x: f32::from_bits(v[0] as u32),
            y: f32::from_bits((v[0] >> 32) as u32),
            z: f32::from_bits(v[1] as u32),
        })
    }
    pub fn sample(&mut self, s: &Services, shortcut: u32, power: bool) -> Option<State> {
        let mut out = State::new();
        let paused = s.paused()?;
        out.radio_volume = s.radio_volume()?;
        out.flags =
            VALID | if paused { PAUSED } else { 0 } | if s.input.in_view() { FOCUSED } else { 0 };
        let p = self.n(s, 4, &[])?;
        let ped = [p[0], p[1]];
        if ped == [0; 2] {
            return None;
        }
        let seated = self.n(s, 5, &ped)?[0] & 255 != 0;
        let index = self.n(s, 1, &[])?[0] as u32;
        let total = s.u32(self.manager + 0x840)? as usize;
        let unlocked = s.u32(self.manager + 0x964)? as usize;
        if unlocked > OFF_INDEX as usize || unlocked > total || total > MAX_SLOTS {
            return None;
        }
        set_current_station_index(index);
        let valid = valid_station_index(index, unlocked, total);
        let selected = valid && self.n(s, 2, &[index as u64])?[0] as u32 == STATION_KEY;
        let retuning = self.n(s, 3, &[])?[0] & 255 != 0;
        let on_foot = self.n(s, 10, &ped)?[0] & 255 != 0;
        let local_on = self.n(s, 11, &[])?[0] & 255 != 0;
        if selected {
            out.flags |= SELECTED
        }
        if self.n(s, 12, &[])?[0] & 255 != 0 {
            out.flags |= DIALOGUE
        }
        if s.native(self.cinematic, &[])?[0] & 255 != 0 {
            out.flags |= CINEMATIC
        }
        out.listener = self.coords(s, ped)?;
        let mut vehicle_ours = false;
        let mut vehicle_powered = false;
        // Query only the current occupied vehicle. Retaining its handle on foot
        // kept its receiver audible after exit even when the tuner was idle.
        if seated {
            let v = self.n(s, 6, &[ped[0], ped[1], 0])?;
            let vehicle = [v[0], v[1]];
            if vehicle != [0; 2] && self.n(s, 7, &vehicle)?[0] & 255 != 0 {
                out.source = self.coords(s, vehicle)?;
                let _lock = s.lock()?;
                let entity = s.call(0x350170, &[vehicle.as_ptr() as u64])?;
                let receiver = if entity != 0 {
                    s.call(0x1be5130, &[entity])? as usize
                } else {
                    0
                };
                if receiver != 0 {
                    vehicle_ours = s.ptr(receiver + 0x1c0) == Some(self.station);
                    vehicle_powered = vehicle_ours
                        && selected
                        && !retuning
                        && s.u8(receiver + 0x3d7) == Some(1)
                        && s.call(0x51235f0, &[entity])? & 255 != 0;
                }
            }
        }
        self.vehicle
            .apply(&mut out, seated, vehicle_ours, vehicle_powered);
        #[repr(C, align(16))]
        struct Camera([f32; 16]);
        let mut camera = Camera([0.; 16]);
        {
            let _lock = s.lock()?;
            s.call(0x520bd90, &[camera.0.as_mut_ptr() as u64])?;
        }
        out.camera = Vec3 {
            x: camera.0[12],
            y: camera.0[13],
            z: camera.0[14],
        };
        out.camera_right = Vec3 {
            x: camera.0[0],
            y: camera.0[1],
            z: camera.0[2],
        };
        if s.call(0x12ac20, &[])? & 255 != 0 {
            out.flags |= WHEEL
        }
        crate::metadata::set_on_foot(on_foot);
        {
            let hints = crate::metadata::hints();
            let input = PersonalInput {
                now_ms: out.timestamp_ns / 1_000_000,
                flags: u32::from(on_foot)
                    | u32::from(on_foot) << 1
                    | u32::from(index == OFF_INDEX) << 2
                    | u32::from(selected) << 3
                    | u32::from(retuning) << 4
                    | u32::from(paused) << 5
                    | u32::from(power) << 6
                    | u32::from(valid && !selected) << 7
                    | u32::from(on_foot && index == OFF_INDEX && !local_on) << 8,
                shortcut,
                station: hints.station,
                prompt: hints.prompt,
                volume: hints.volume,
                style_off: hints.style_off,
                label_at: hints.label_at,
                prompt_at: hints.prompt_at,
            };
            unsafe { backend::sr_personal_step(self.personal as *mut _, &input, &mut out) };
        }
        Some(out)
    }
}
