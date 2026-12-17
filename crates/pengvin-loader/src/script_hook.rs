//! The title 1.0.2.1 only (PE timestamp 1794606036); every address is an offset in that image.
//! The hook replaces `script_call`'s first 14 bytes with `jmp [rip+0]; dq stub`; the stub ticks only on a new frame, and an outermost call, so no frame of ours is on the stack while title code runs.
//! A native that faults ends the run: only natives whose handlers were read are called.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

use anyhow::{Result, bail};

use crate::geometry_probe::{self, CANDIDATES, Probe};

const TIMESTAMP: u32 = 1_794_606_036;
const SCRIPT_CALL: usize = 0x3de_1f10;
const SCRIPT_CALL_HEAD: [u8; 14] = [
    0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xEC, 0x30,
];
const SCRIPT_INTERPRET: usize = 0x3de_2550;
const SCRIPT_INTERPRET_HEAD: [u8; 19] = [
    0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x81, 0xEC, 0xD8,
    0x04, 0x00, 0x00,
];
const FRAME_NUMBER: usize = 0xa94_37ac;
const PLAYER_PED: usize = 0xab5_6e38;
const TLS_SCRIPT_THREAD: usize = 0x1478;
const TLS_SCRIPT_ID: usize = 0xf38;
const TLS_VM_READY: usize = 0xf48;
/// `thread+8` is its instance; the instance's id at +0x348 (`script_call` +0x3de1f1e, +0x3de1f37).
const THREAD_INSTANCE: usize = 0x8;
/// The thread's calls under way: `script_call` adds one before the interpreter (+0x3de1fe2) and
/// takes it off after (+0x3de20a0).
const THREAD_CALLS: usize = 0x60;
const INSTANCE_ID: usize = 0x348;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Native {
    PlayerPedId,
    GetEntityCoords,
    SetEntityHeading,
    FreezeEntityPosition,
    RequestCollisionAtCoord,
    HasCollisionLoadedAroundEntity,
    SetMaxWantedLevel,
    SetEntityInvincible,
    GetGameTimer,
    StartPlayerTeleport,
    UpdatePlayerTeleport,
    IsPlayerTeleportActive,
    StopPlayerTeleport,
    GetClockHours,
    GetClockMinutes,
    SetClockTime,
    SetEntityCoordsNoOffset,
    SetEntityCollision,
    GetGroundZ,
    SetCamRelative,
    GetVehiclePedIsUsing,
    SetPedIntoVehicle,
    CreateVehicle,
    SetWeatherType,
    GetWeather,
    GetHeading,
    GetWaterHeight,
    RequestScriptSave,
    GetWantedLevel,
    ClearWantedLevel,
    AutosaveEnabled,
    GetEntityHealth,
    GetEntityMaxHealth,
    SetEntityHealth,
    SetVehicleFixed,
    GetVehicleEngineHealth,
    GetVehicleBodyHealth,
    GetVehiclePetrolTankHealth,
    SetVehicleEngineHealth,
    SetVehicleBodyHealth,
    SetVehiclePetrolTankHealth,
    GetLeftHeadlightDamaged,
    GetRightHeadlightDamaged,
    SetCamActive,
    DoesCamExist,
    SetCamCoord,
    SetCamRot,
    SetCamFov,
    GetFinalRenderedCamCoord,
    GetFinalRenderedCamRot,
    ProbeRay,
    ProbeSweep,
    ProbeResult,
}

/// The last four are the engine's own teleport; their ids were read in their handlers, which have the usual shape.
pub(crate) const NATIVES: [(Native, &str, u64, usize); 16] = [
    (
        Native::PlayerPedId,
        "PLAYER_PED_ID",
        0x6471_F11F_F69D_8A77,
        0x450_4480,
    ),
    (
        Native::GetEntityCoords,
        "GET_ENTITY_COORDS",
        0x6C66_0BB2_5792_A0F9,
        0x3c0_9d00,
    ),
    (
        Native::SetEntityHeading,
        "SET_ENTITY_HEADING",
        0xBA3B_9AE4_30D4_63F9,
        0x3c1_3b80,
    ),
    (
        Native::FreezeEntityPosition,
        "FREEZE_ENTITY_POSITION",
        0x294E_68AB_8261_0485,
        0x3c0_8a00,
    ),
    (
        Native::RequestCollisionAtCoord,
        "REQUEST_COLLISION_AT_COORD",
        0x9D5F_CC36_F5C8_DF0E,
        0x446_9e80,
    ),
    (
        Native::HasCollisionLoadedAroundEntity,
        "HAS_COLLISION_LOADED_AROUND_ENTITY",
        0xAD46_30A3_414E_9FF6,
        0x3c0_ce60,
    ),
    (
        Native::SetMaxWantedLevel,
        "SET_MAX_WANTED_LEVEL",
        0x11DC_91E6_D75B_42D3,
        0x3e9_0b70,
    ),
    (
        Native::SetEntityInvincible,
        "SET_ENTITY_INVINCIBLE",
        0x3BD9_0347_5A3C_78C9,
        0x3c1_4370,
    ),
    (
        Native::GetGameTimer,
        "GET_GAME_TIMER",
        0x582C_0998_B098_1713,
        0x3e8_5810,
    ),
    (
        Native::StartPlayerTeleport,
        "START_PLAYER_TELEPORT",
        0xA122_59A4_2077_DD3A,
        0x450_9330,
    ),
    (
        Native::UpdatePlayerTeleport,
        "UPDATE_PLAYER_TELEPORT",
        0x8D34_043E_3C62_31B9,
        0x450_ac70,
    ),
    (
        Native::IsPlayerTeleportActive,
        "IS_PLAYER_TELEPORT_ACTIVE",
        0x787C_014A_F7A1_1514,
        0x450_3460,
    ),
    (
        Native::StopPlayerTeleport,
        "STOP_PLAYER_TELEPORT",
        0xB99F_E417_F7A7_479E,
        0x450_93d0,
    ),
    (
        Native::GetClockHours,
        "GET_CLOCK_HOURS",
        0x3D4E_6E66_37D3_0DF7,
        0x3cd_0e10,
    ),
    (
        Native::GetClockMinutes,
        "GET_CLOCK_MINUTES",
        0x47DC_2440_B1E9_DDCE,
        0x3cd_0e60,
    ),
    (
        Native::SetClockTime,
        "SET_CLOCK_TIME",
        0x04D2_1127_C5AD_3A60,
        0x3cd_69a0,
    ),
];

const DOWNTOWN_NATIVES: [(Native, &str, u64, usize); 8] = [
    (
        Native::SetEntityCoordsNoOffset,
        "SET_ENTITY_COORDS_NO_OFFSET",
        0x53E2_5C7A_DC65_CCAE,
        0x3C1_36D0,
    ),
    (
        Native::SetEntityCollision,
        "SET_ENTITY_COLLISION",
        0xF6BA_C473_0990_7DF6,
        0x3C1_34D0,
    ),
    (
        Native::GetGroundZ,
        "GET_GROUND_Z_AND_NORMAL_FOR_3D_COORD",
        0x9CE6_1954_D5D6_3565,
        0x3E8_5910,
    ),
    (
        Native::SetCamRelative,
        "_0x9DE5429C2D9AB686 (camera heading, pitch, rate)",
        0x9DE5_429C_2D9A_B686,
        0x3CC_DBD0,
    ),
    (
        Native::GetVehiclePedIsUsing,
        "GET_VEHICLE_PED_IS_USING",
        0xE5D1_5782_9F6B_52FE,
        0x4BF_5050,
    ),
    (
        Native::SetPedIntoVehicle,
        "SET_PED_INTO_VEHICLE",
        0x61E3_F9C2_08A4_F29D,
        0x4BF_8EA0,
    ),
    (
        Native::CreateVehicle,
        "VI_CREATE_VEHICLE_ASYNC",
        0xE964_9529_58DE_F7B3,
        0x4A8_0260,
    ),
    (
        Native::SetWeatherType,
        "SET_WEATHER_TYPE",
        0x01F6_A4A5_A6E8_B0E5,
        0x3E9_20D0,
    ),
];
const MENU_NATIVES: [(Native, &str, u64, usize); 19] = [
    (Native::GetWeather, "GET_NEXT_WEATHER_TYPE_HASH_NAME", 0x09D5_557C_AEFD_E2C9, 0x3E8_6810),
    (Native::GetHeading, "GET_ENTITY_HEADING", 0x91D0_AAF8_3DCF_226A, 0x3C0_9ED0),
    (Native::GetWaterHeight, "GET_WATER_HEIGHT_NO_WAVES", 0x5D9D_3FC0_230C_96F5, 0x4A8_7930),
    (Native::RequestScriptSave, "REQUEST_SCRIPT_SAVE", 0xC558_FB94_2845_F764, 0x446_1180),
    (
        Native::GetWantedLevel,
        "GET_PLAYER_WANTED_LEVEL",
        0xF674_0262_543A_CD06,
        0x3E8_85A0,
    ),
    (
        Native::ClearWantedLevel,
        "CLEAR_PLAYER_WANTED_LEVEL",
        0x6D73_8559_B1B4_6693,
        0x3E8_3400,
    ),
    (
        Native::AutosaveEnabled,
        "SAVEGAME_IS_AUTOSAVE_ENABLED",
        0x3CFB_9100_DA26_9303,
        0x446_1D20,
    ),
    (
        Native::GetEntityHealth,
        "GET_ENTITY_HEALTH",
        0x158C3F087DC97878,
        0x3C09F50,
    ),
    (
        Native::GetEntityMaxHealth,
        "GET_ENTITY_MAX_HEALTH",
        0x92E8F3C3EA28A89F,
        0x3C0A3E0,
    ),
    (
        Native::SetEntityHealth,
        "SET_ENTITY_HEALTH",
        0x742054EA53D89812,
        0x3C13BE0,
    ),
    (
        Native::SetVehicleFixed,
        "SET_VEHICLE_FIXED",
        0x562E51A9867EED7D,
        0x4A93300,
    ),
    (
        Native::GetVehicleEngineHealth,
        "GET_VEHICLE_ENGINE_HEALTH",
        0xBC4DDF7E6F240053,
        0x4A865D0,
    ),
    (
        Native::GetVehicleBodyHealth,
        "GET_VEHICLE_BODY_HEALTH",
        0x81CC3E91BDEEC47A,
        0x4A86150,
    ),
    (
        Native::GetVehiclePetrolTankHealth,
        "GET_VEHICLE_PETROL_TANK_HEALTH",
        0x92AF6741E1A564CA,
        0x4A87020,
    ),
    (
        Native::SetVehicleEngineHealth,
        "SET_VEHICLE_ENGINE_HEALTH",
        0x74B9AB107423A466,
        0x4A93100,
    ),
    (
        Native::SetVehicleBodyHealth,
        "SET_VEHICLE_BODY_HEALTH",
        0x0D73985FAA33551B,
        0x4A91FD0,
    ),
    (
        Native::SetVehiclePetrolTankHealth,
        "SET_VEHICLE_PETROL_TANK_HEALTH",
        0x1C4136B3954D6E71,
        0x4A94170,
    ),
    (
        Native::GetLeftHeadlightDamaged,
        "GET_IS_LEFT_VEHICLE_HEADLIGHT_DAMAGED",
        0x91C3DD274DB23C2B,
        0x4A838A0,
    ),
    (
        Native::GetRightHeadlightDamaged,
        "GET_IS_RIGHT_VEHICLE_HEADLIGHT_DAMAGED",
        0xBC956B2BF73179A5,
        0x4A83900,
    ),
];
const FLIGHT_NATIVES: [(Native, &str, u64, usize); 5] = [
    (Native::SetCamActive, "SET_CAM_ACTIVE", 0x9EC7_FF37_78D6_A435, 0x3CD_64A0),
    (Native::DoesCamExist, "DOES_CAM_EXIST", 0x89B0_28FB_EAC5_2BA8, 0x3CD_0250),
    (Native::SetCamCoord, "SET_CAM_COORD", 0x611B_6219_0611_82BE, 0x3CD_6540),
    (Native::SetCamRot, "SET_CAM_ROT", 0xF528_78E6_9C20_597E, 0x3CD_67E0),
    (Native::SetCamFov, "SET_CAM_FOV", 0x7726_2BD6_D899_91A6, 0x3CD_6640),
];
// The camera frame generation is given (`display.frame_generation`): ids and handlers as ScriptHook VI's NativeDB has
// them for 1.0.2.1 ("corroborated"), each `mov rcx, id` found once in the executable, in its handler.
const CAMERA_NATIVES: [(Native, &str, u64, usize); 2] = [
    (Native::GetFinalRenderedCamCoord, "GET_FINAL_RENDERED_CAM_COORD", 0x13D4_BE90_ACAD_1FDA, 0x3CD_2F10),
    (Native::GetFinalRenderedCamRot, "GET_FINAL_RENDERED_CAM_ROT", 0x7A22_D935_9FD9_7A42, 0x3CD_3090),
];
const TOTAL_NATIVES: usize = NATIVES.len()
    + DOWNTOWN_NATIVES.len()
    + MENU_NATIVES.len()
    + FLIGHT_NATIVES.len()
    + CAMERA_NATIVES.len()
    + CANDIDATES.len();

fn native_name(index: usize) -> &'static str {
    NATIVES
        .iter()
        .chain(&DOWNTOWN_NATIVES)
        .chain(&MENU_NATIVES)
        .chain(&FLIGHT_NATIVES)
        .chain(&CAMERA_NATIVES)
        .chain(&CANDIDATES)
        .nth(index)
        .map_or("?", |e| e.1)
}

/// An id counts when `48 B9 <id>` (`mov rcx, id`) is in `.text` exactly once, in a function that starts with the handlers' shape.
pub(crate) fn find_handlers(
    image: &[u8],
    text: std::ops::Range<usize>,
    functions: &[(u32, u32)],
    ids: &[u64],
) -> Vec<Result<usize, String>> {
    let mut hits: Vec<Vec<usize>> = vec![Vec::new(); ids.len()];
    let code = &image[text.clone()];
    let mut i = 0;
    while i + 10 <= code.len() {
        match code[i..code.len() - 9].iter().position(|&b| b == 0x48) {
            None => break,
            Some(k) => i += k,
        }
        if code[i + 1] == 0xB9 {
            let value = u64::from_le_bytes(code[i + 2..i + 10].try_into().unwrap_or_default());
            if let Some(n) = ids.iter().position(|&id| id == value) {
                hits[n].push(text.start + i);
            }
        }
        i += 1;
    }
    hits.into_iter()
        .zip(ids)
        .map(|(sites, id)| {
            let [site] = sites[..] else {
                return Err(format!("id {id:#018x}: `mov rcx, id` found {} times, not once", sites.len()));
            };
            let at = functions.partition_point(|&(begin, _)| begin as usize <= site);
            let Some(&(begin, end)) = at.checked_sub(1).and_then(|k| functions.get(k)) else {
                return Err(format!("id {id:#018x} at +{site:#x}: in no function of .pdata"));
            };
            if site >= end as usize {
                return Err(format!("id {id:#018x} at +{site:#x}: in no function of .pdata"));
            }
            let start = begin as usize;
            if handler_shape(image, start, site) {
                Ok(start)
            } else {
                Err(format!("id {id:#018x} at +{site:#x}: its function +{start:#x} does not start as a native's handler"))
            }
        })
        .collect()
}

/// `mov r, rcx` (`48 89 C8+r`) is absent in STOP_PLAYER_TELEPORT; the `js` goes to the `mov rax, [r]` (`48 8B`) 3 bytes before `site`.
fn handler_shape(image: &[u8], start: usize, site: usize) -> bool {
    let Some(head) = image.get(start..start + 40) else {
        return false;
    };
    (0..24).any(|k| {
        if head[k..k + 4] != [0x83, 0x79, 0x10, 0x00] {
            return false;
        }
        let j = if head[k + 4] == 0x48 && head[k + 5] == 0x89 && head[k + 6] & 0xF8 == 0xC8 {
            k + 7
        } else {
            k + 4
        };
        let target = match head[j] {
            0x78 => (start + j + 2).wrapping_add_signed(isize::from(head[j + 1] as i8)),
            0x0F if head[j + 1] == 0x88 => {
                let rel = i32::from_le_bytes(head[j + 2..j + 6].try_into().unwrap_or_default());
                (start + j + 6).wrapping_add_signed(rel as isize)
            }
            _ => return false,
        };
        target + 3 == site && image.get(target..target + 2) == Some(&[0x48, 0x8B][..])
    })
}

fn functions(base: usize, pdata: &pengvin_pe::SectionInfo) -> Vec<(u32, u32)> {
    let count = pdata.virtual_size as usize / 12;
    // SAFETY: `.pdata` is part of the mapped image, `count` entries of 12 bytes.
    let words =
        unsafe { std::slice::from_raw_parts((base + pdata.rva as usize) as *const u32, count * 3) };
    let mut all: Vec<(u32, u32)> = words
        .as_chunks::<3>()
        .0
        .iter()
        .map(|w| (w[0], w[1]))
        .filter(|&(b, e)| b != 0 && e > b)
        .collect();
    all.sort_unstable();
    all
}

const D_FRAME_AT: usize = 0x00;
const D_LAST_FRAME: usize = 0x08;
const D_STILL: usize = 0x0C;
const D_TICK: usize = 0x10;
const D_FUNCTION: usize = 0x20;
const D_UNWIND: usize = 0x30;
const C_TRAMPOLINE: usize = 21;
const C_SLOW: usize = 0x40;
const PAGE: usize = 0x1000;
const SLOW_PROLOGUE: u8 = 17;

pub(crate) struct Stub {
    code: usize,
    target: usize,
}

impl Stub {

    unsafe fn build_with_head(
        target: usize,
        frame_at: usize,
        tick: usize,
        head_len: usize,
    ) -> Result<Stub> {
        if !(14..=C_SLOW - C_TRAMPOLINE - 14).contains(&head_len) {
            bail!("script hook prologue does not fit the trampoline");
        }
        // The stub is assembled for its code at offset 0 and its data page at `PAGE`: every jump and
        // load in it is relative to itself, so the kernel may put the mapping where it likes.
        let (code, data) = (0usize, PAGE);
        // SAFETY: the caller checked this exact prologue and its mapped bounds.
        let moved = unsafe { std::slice::from_raw_parts(target as *const u8, head_len) };
        let mut c = Vec::with_capacity(256);
        let rip_to = |c: &Vec<u8>, len_after: usize, to: usize| {
            ((to as i64) - ((code + c.len() + len_after) as i64)) as i32
        };
        c.extend([0x48, 0x8B, 0x05]);
        c.extend(rip_to(&c, 4, data + D_FRAME_AT).to_le_bytes());
        c.extend([0x8B, 0x00, 0x3B, 0x05]);
        c.extend(rip_to(&c, 4, data + D_LAST_FRAME).to_le_bytes());
        c.extend([0x0F, 0x85]);
        c.extend(rip_to(&c, 4, code + C_SLOW).to_le_bytes());
        debug_assert_eq!(c.len(), C_TRAMPOLINE);
        c.extend_from_slice(moved);
        c.extend([0xFF, 0x25, 0, 0, 0, 0]);
        c.extend(((target + head_len) as u64).to_le_bytes());
        c.resize(C_SLOW, 0xCC);
        c.extend([0x51, 0x52, 0x41, 0x50, 0x41, 0x51, 0x41, 0x52, 0x41, 0x53]);
        c.extend([0x48, 0x81, 0xEC, 0x88, 0, 0, 0]);
        debug_assert_eq!(c.len(), C_SLOW + usize::from(SLOW_PROLOGUE));
        for (n, modrm) in [0x44u8, 0x4C, 0x54, 0x5C, 0x64, 0x6C]
            .into_iter()
            .enumerate()
        {
            c.extend([0x0F, 0x11, modrm, 0x24, 0x20 + 0x10 * n as u8]);
        }
        c.extend([0x48, 0x8B, 0x8C, 0x24, 0xB0, 0, 0, 0]);
        c.extend([0xFF, 0x15]);
        c.extend(rip_to(&c, 4, data + D_TICK).to_le_bytes());
        for (n, modrm) in [0x44u8, 0x4C, 0x54, 0x5C, 0x64, 0x6C]
            .into_iter()
            .enumerate()
        {
            c.extend([0x0F, 0x10, modrm, 0x24, 0x20 + 0x10 * n as u8]);
        }
        c.extend([0x48, 0x81, 0xC4, 0x88, 0, 0, 0]);
        c.extend([0x41, 0x5B, 0x41, 0x5A, 0x41, 0x59, 0x41, 0x58, 0x5A, 0x59]);
        c.push(0xE9);
        c.extend(rip_to(&c, 4, code + C_TRAMPOLINE).to_le_bytes());
        let slow_end = c.len();
        // The slow part's unwind data: version 1, no handler, the prologue's codes from the last.
        let mut unwind = vec![1u8, SLOW_PROLOGUE, 8, 0];
        unwind.extend([SLOW_PROLOGUE, 0x01, 0x88 / 8, 0]);
        for (end, reg) in [(10u8, 11u8), (8, 10), (6, 9), (4, 8), (2, 2), (1, 1)] {
            unwind.extend([end, reg << 4]);
        }
        if c.len() > PAGE {
            bail!("script hook stub is longer than its page");
        }
        let (code, data) = pengvin_linux::mem::code_with_data(&c, PAGE)
            .map(|(code, data)| (code.as_ptr() as usize, data.as_ptr() as usize))
            .map_err(|e| anyhow::anyhow!("mapping the script hook's stub failed: {e}"))?;
        debug_assert_eq!(data, code + PAGE);
        // SAFETY: the data page is ours and writable; the code was written and sealed by the mapping.
        unsafe {
            ((data + D_FRAME_AT) as *mut u64).write(frame_at as u64);
            ((data + D_LAST_FRAME) as *mut u32).write(0);
            ((data + D_STILL) as *mut u32).write(0);
            ((data + D_TICK) as *mut u64).write(tick as u64);
            let entry = (data + D_FUNCTION) as *mut [u32; 3];
            entry.write([C_SLOW as u32, slow_end as u32, (PAGE + D_UNWIND) as u32]);
            std::ptr::copy_nonoverlapping(
                unwind.as_ptr(),
                (data + D_UNWIND) as *mut u8,
                unwind.len(),
            );
        }
        // SAFETY: the entry and its unwind data are in the data page, which is never unmapped.
        if !unsafe { crate::add_function_table((data + D_FUNCTION) as *const crate::RuntimeFunction, 1, code as u64) } {
            bail!("registering the script hook stub's unwind data failed");
        }
        Ok(Stub { code, target })
    }

    pub(crate) fn entry(&self) -> usize {
        self.code
    }

    pub(crate) fn last_frame(&self) -> &'static AtomicU32 {
        // SAFETY: the data page lives as long as the process; 4-byte aligned.
        unsafe { AtomicU32::from_ptr((self.code + PAGE + D_LAST_FRAME) as *mut u32) }
    }

    /// Ticks again on each new value of the `u32` at `frame_at` after a [`Stub::hold`].
    pub(crate) fn release(&self, frame_at: usize) {
        // SAFETY: our data page; an aligned 8-byte store, which the stub reads whole.
        unsafe {
            AtomicUsize::from_ptr((self.code + PAGE + D_FRAME_AT) as *mut usize).store(frame_at, Ordering::Release)
        };
    }

    /// No more ticks: the stub compares a cell that stays 0 with the last frame, set to 0.
    pub(crate) fn hold(&self) {
        let data = self.code + PAGE;
        self.last_frame().store(0, Ordering::Relaxed);
        // SAFETY: our data page; an aligned 8-byte store, which the stub reads whole.
        unsafe {
            AtomicUsize::from_ptr((data + D_FRAME_AT) as *mut usize)
                .store(data + D_STILL, Ordering::Release)
        };
    }

    /// # Safety
    /// No thread runs the target's first 14 bytes meanwhile (no title thread runs yet).
    pub(crate) unsafe fn patch(&self) -> Result<()> {
        let mut jump = [0xFF, 0x25, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        jump[6..].copy_from_slice(&(self.code as u64).to_le_bytes());
        // SAFETY: the target's 14 bytes are code of a mapped image (or a test's page).
        unsafe { pengvin_linux::mem::patch(self.target, 14, |bytes| bytes.copy_from_slice(&jump)) }
            .map_err(|e| anyhow::anyhow!("making the script call writable failed: {e}"))
    }
}

struct Hook {
    base: usize,
    size: usize,
    stub: Stub,
    handlers: [usize; TOTAL_NATIVES],
    downtown: bool,
    menu: bool,
    flight: bool,
    /// The camera natives are bound: each tick gives frame generation the rendered camera.
    camera: bool,
    holdable: bool,
    probe: Option<std::sync::Mutex<Probe>>,
}

static HOOK: OnceLock<Hook> = OnceLock::new();
static HELD: AtomicBool = AtomicBool::new(false);

/// Lets a hook installed held start ticking: a benchmark was asked for.
pub(crate) fn release_held() {
    if HELD.swap(false, Ordering::SeqCst)
        && let Some(hook) = HOOK.get()
    {
        hook.stub.release(hook.base + FRAME_NUMBER);
        tracing::info!("script hook: released for a benchmark");
    }
}

fn hold_again(hook: &Hook) {
    let asks = crate::route::flight::asks();
    let armed = LANDING_GAMEPLAY.get().is_some_and(|landing| (landing.armed)());
    if !crate::route::flight::settled(armed) {
        return;
    }
    hook.stub.hold();
    HELD.store(true, Ordering::SeqCst);
    crate::route::flight::stand_down();
    if crate::route::flight::asks() == asks {
        tracing::info!("script hook: held again after the benchmark");
    } else {
        crate::route::flight::activate();
    }
}

pub(crate) fn process_ms() -> u128 {
    process_us() / 1000
}
pub(crate) fn process_us() -> u128 {
    static START: OnceLock<std::time::Instant> = OnceLock::new();
    START
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_micros()
}
static BUSY: AtomicBool = AtomicBool::new(false);
static TICKED: AtomicU32 = AtomicU32::new(0);
static SKIPPED: AtomicU32 = AtomicU32::new(0);

static IN_NATIVE: AtomicUsize = AtomicUsize::new(0);
static TICK_SINCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static NATIVE_US: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static TICK_TID: AtomicU32 = AtomicU32::new(0);
static TICK_ENDED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[derive(Clone, Copy)]
struct Moment {
    native: usize,
    native_us: u64,
    tick_since_ms: u64,
    tick_ended_us: u64,
    ticks: u32,
    tid: u32,
}

impl Moment {
    fn line(self, now_us: u64, fault_tid: u32) -> String {
        let ms = |us: u64| now_us.saturating_sub(us) as f64 / 1000.0;
        let (tid, ticks) = (self.tid, self.ticks);
        let doing = if self.native != 0 {
            let name = native_name(self.native - 1);
            let call = ms(self.native_us);
            format!("{name} in call for {call:.1} ms on thread {tid}")
        } else if self.tick_since_ms != 0 {
            let since = ms((self.tick_since_ms - 1) * 1000);
            format!("no native in call, tick {ticks} under way for {since:.1} ms on thread {tid}")
        } else if self.tick_ended_us != 0 {
            let ago = ms(self.tick_ended_us - 1);
            format!("no native in call, tick {ticks} ended {ago:.1} ms ago on thread {tid}")
        } else {
            "no tick of ours yet".to_owned()
        };
        let tick = if self.native != 0 {
            format!(", tick {ticks}")
        } else {
            String::new()
        };
        format!("[seh] script hook: {doing} (the fault is on thread {fault_tid}){tick}\n")
    }
}

/// Reads atomics only and takes no lock, as it runs inside the report.
pub(crate) fn at_fault() -> Option<String> {
    HOOK.get()?;
    let moment = Moment {
        native: IN_NATIVE.load(Ordering::Acquire),
        native_us: NATIVE_US.load(Ordering::Relaxed),
        tick_since_ms: TICK_SINCE.load(Ordering::Relaxed),
        tick_ended_us: TICK_ENDED.load(Ordering::Relaxed),
        ticks: TICKED.load(Ordering::Relaxed),
        tid: TICK_TID.load(Ordering::Relaxed),
    };
    Some(moment.line(process_us() as u64, pengvin_linux::thread::tid()))
}

/// A tick or native call that has not returned for 5 s, or the title's frame number standing for 5 s, is a stall (the title's own watchdog ends the process 30 s into a freeze).
fn watch(base: usize) {
    let spawned = pengvin_linux::thread::spawn(pengvin_linux::thread::Class::Background, "pengvin-script-watch", 0, move || {
        let (mut frame_was, mut same_since, mut told) = (0u32, process_ms(), false);
        loop {
            std::thread::sleep(std::time::Duration::from_secs(1));
            let now = process_ms();
            // SAFETY: the title's frame number, in `.data`.
            let frame = unsafe { ((base + FRAME_NUMBER) as *const u32).read_volatile() };
            if frame != frame_was {
                (frame_was, same_since, told) = (frame, now, false);
                continue;
            }
            if told || now - same_since < 5000 || frame == 0 {
                continue;
            }
            told = true;
            let since = TICK_SINCE.load(Ordering::Relaxed);
            let native = IN_NATIVE.load(Ordering::Relaxed);
            let inside = match (since, native) {
                (0, _) => "no tick of ours under way".to_owned(),
                (t, 0) => format!("a tick of ours under way for {} ms, not in a native", now.saturating_sub(u128::from(t - 1))),
                (t, n) => format!("a tick of ours under way for {} ms, in {}", now.saturating_sub(u128::from(t - 1)), native_name(n - 1)),
            };
            let chain = CHAIN.lock().map(|c| c.clone()).unwrap_or_default();
            tracing::error!("script hook: the title's frame number has stood at {frame} for {} ms; {inside}; the tick's title chain {chain}", now - same_since);
            for line in pengvin_linux::wait::standing(std::time::Duration::from_millis((now - same_since) as u64)) {
                tracing::error!("script hook: standing wait: {line}");
            }
        }
    });
    if let Err(e) = spawned {
        tracing::warn!("script hook: no watch thread: {e}");
    }
}

pub(crate) fn chain() -> String {
    CHAIN.lock().map(|c| c.clone()).unwrap_or_default()
}

#[repr(C)]
struct Context {
    args: *mut u64,
    ret: *mut u64,
    argc: i32,
    retc: u32,
}

#[repr(C, align(16))]
pub(crate) struct Cells(pub(crate) [u64; 16]);

pub(crate) struct Natives<'a>(&'a Hook, usize);

impl Natives<'_> {
    pub(crate) fn script_thread(&self) -> usize {
        self.1
    }
    pub(crate) fn title_base(&self) -> usize {
        self.0.base
    }
    pub(crate) fn call(&self, native: Native, args: &mut Cells, argc: usize, retc: usize) -> Cells {
        let mut ret = Cells([0; 16]);
        assert!(argc <= args.0.len() && retc <= ret.0.len());
        let handler = self.0.handlers[native as usize];
        assert_ne!(handler, 0, "unbound native {native:?}");
        let mut context = Context {
            args: args.0.as_mut_ptr(),
            ret: if retc == 0 {
                std::ptr::null_mut()
            } else {
                ret.0.as_mut_ptr()
            },
            argc: argc as i32,
            retc: retc as u32,
        };
        // SAFETY: a handler found by its id at install, of the shape `fn(context*)`; the cells
        // are what its body reads (each caller in `route/tour.rs` says which).
        let f: extern "win64" fn(*mut Context) = unsafe { std::mem::transmute(handler) };
        NATIVE_US.store(process_us() as u64, Ordering::Relaxed);
        IN_NATIVE.store(native as usize + 1, Ordering::Release);
        f(&mut context);
        IN_NATIVE.store(0, Ordering::Relaxed);
        ret
    }
}

extern "win64" fn script_tick(thread: usize) {
    let Some(hook) = HOOK.get() else { return };
    if BUSY.swap(true, Ordering::Acquire) {
        return;
    }
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| tick(hook, thread)));
    match result {
        Ok(exit) => {
            BUSY.store(false, Ordering::Release);
            if let Some(exit) = exit {
                exit.request();
            }
        }
        Err(_) => {
            crate::route::flight::disarm();
            tracing::error!("script hook: the tick panicked; no more ticks");
            hook.stub.hold();
            BUSY.store(false, Ordering::Release);
        }
    }
}

static CHAIN: pengvin_probe::Mutex<String> = pengvin_probe::Mutex::new(String::new());

fn title_chain(_base: usize, _size: usize, _depth: usize) -> Vec<u32> {
    Vec::new()
}

struct ScriptContext {
    current: *mut usize,
    was: usize,
    id: *mut u32,
    id_was: u32,
}
impl Drop for ScriptContext {
    fn drop(&mut self) {
        TICK_SINCE.store(0, Ordering::Relaxed);
        TICK_ENDED.store(process_us() as u64 + 1, Ordering::Relaxed);
        // SAFETY: pointers into this same call's live title TLS.
        unsafe {
            self.id.write(self.id_was);
            self.current.write(self.was);
        }
    }
}

struct LandingGameplayObserver {
    armed: fn() -> bool,
    pending: fn() -> bool,
    observe: fn(bool),
}

static LANDING_GAMEPLAY: OnceLock<LandingGameplayObserver> = OnceLock::new();

pub fn observe_landing_gameplay(armed: fn() -> bool, pending: fn() -> bool, observe: fn(bool)) {
    let _ = LANDING_GAMEPLAY.set(LandingGameplayObserver { armed, pending, observe });
}

fn tick(hook: &Hook, thread: usize) -> Option<crate::route::flight::BenchmarkExit> {
    // SAFETY: reads of the title's globals (in `.data`) and of this thread's block.
    unsafe {
        let frame = ((hook.base + FRAME_NUMBER) as *const u32).read_volatile();
        let block = crate::title_tls::title_block()?;
        let current = (block + TLS_SCRIPT_THREAD) as *mut usize;
        let was = current.read();
        let running = |t: usize| t != 0 && ((t + THREAD_CALLS) as *const u32).read() != 0;
        let eligible = if thread == 0 || ((block + TLS_VM_READY) as *const u8).read() == 0 {
            false
        } else if hook.downtown || hook.menu {
            // Do not enter from recursive interpreter calls.
            was == thread && ((thread + THREAD_CALLS) as *const u32).read() == 1
        } else {
            !running(thread) && !running(was)
        };
        if !eligible {
            let skipped = SKIPPED.fetch_add(1, Ordering::Relaxed) + 1;
            if skipped == 100_000 && TICKED.load(Ordering::Relaxed) == 0 {
                tracing::warn!("script hook: {skipped} calls on new frames and none outermost yet");
            }
            return None;
        }
        if TICKED.fetch_add(1, Ordering::Relaxed) == 0 {
            tracing::info!(
                "script hook: first tick, title frame {frame}, after {} calls passed by",
                SKIPPED.load(Ordering::Relaxed)
            );
        }
        let instance = ((thread + THREAD_INSTANCE) as *const usize).read();
        if instance == 0 {
            return None;
        }
        let thread_id = ((instance + INSTANCE_ID) as *const u32).read();
        let ped = ((hook.base + PLAYER_PED) as *const usize).read_volatile();
        if hook.downtown && ped == 0 {
            hook.stub.last_frame().store(frame, Ordering::Relaxed);
            return None;
        }
        let id = (block + TLS_SCRIPT_ID) as *mut u32;
        let id_was = id.read();
        TICK_TID.store(pengvin_linux::thread::tid(), Ordering::Relaxed);
        let _scope = ScriptContext {
            current,
            was,
            id,
            id_was,
        };
        let natives = Natives(hook, thread);
        if hook.downtown {
            if id_was != thread_id || !crate::route::downtown::owns_tick(&natives, frame, thread_id) {
                if crate::route::downtown::finished() {
                    hook.stub.hold();
                }
                return None;
            }
        } else if !hook.menu {
            current.write(thread);
            id.write(thread_id);
        }
        TICK_SINCE.store(process_ms() as u64 + 1, Ordering::Relaxed);
        static WORLD_FRAME: AtomicU32 = AtomicU32::new(u32::MAX);
        let tick_world = WORLD_FRAME.swap(frame, Ordering::Relaxed) != frame;
        if !hook.menu {
            hook.stub.last_frame().store(frame, Ordering::Relaxed);
        }
        if tick_world && !hook.downtown && crate::route::tour::wants_chain() {
            let chain: Vec<String> = title_chain(hook.base, hook.size, 10)
                .iter()
                .map(|r| format!("+{r:#x}"))
                .collect();
            if let Ok(mut c) = CHAIN.lock() {
                *c = chain.join("<");
            }
        }
        if hook.camera {
            *CAMERA.lock().unwrap_or_else(|e| e.into_inner()) = rendered_camera(&natives);
        }
        if hook.downtown {
            crate::route::downtown::tick(&natives);
            if crate::route::downtown::finished() {
                hook.stub.hold();
            }
        } else {
            if hook.flight && crate::route::flight::requested() {
                if tick_world {
                    crate::route::flight::service_benchmark_results();
                    if let Some(landing) = LANDING_GAMEPLAY.get()
                        && (landing.pending)()
                        && !crate::keyboard_events::IN_MENU.load(Ordering::Acquire)
                        && pengvin_win32::window::focused()
                    {
                        (landing.observe)(crate::route::flight::benchmark_gameplay_ready(ped != 0, &natives));
                    }
                }
                let (active, exit) =
                    crate::route::flight::tick(frame, ped != 0, &natives, tick_world);
                if tick_world
                    && ped != 0
                    && exit.is_none()
                    && let Some(probe) = &hook.probe
                    && let Ok(mut probe) = probe.try_lock()
                {
                    probe.tick(frame, &natives);
                }
                if active {
                    hook.stub.last_frame().store(frame, Ordering::Relaxed);
                    return exit;
                }
                if hook.holdable && tick_world {
                    hold_again(hook);
                }
            }
            if tick_world {
                crate::route::tour::tick(frame, ped != 0, &natives);
                crate::route::scene::tick(frame, ped != 0, &natives);
            }
            if hook.menu && !crate::mod_menu::tick(frame, ped != 0, &natives) {
                hook.stub.last_frame().store(frame, Ordering::Relaxed);
            }
        }
    }
    None
}

pub use crate::route::flight::{
    BENCHMARK_CLOCK, BENCHMARK_INVINCIBLE, BENCHMARK_MAX_WANTED_LEVEL, BENCHMARK_WEATHER,
    BenchmarkAvailability, BenchmarkExportAck, BenchmarkFlightEvent, BenchmarkFlightHooks, BenchmarkOrigin,
    BenchmarkResults, BenchmarkResultsAction, BenchmarkResultsHooks, BenchmarkRunOutcome,
    BenchmarkSegment, BenchmarkSessionEvent, BenchmarkSessionHooks, BenchmarkStart, activate as arm_benchmark,
    benchmark_availability,
    benchmark_curtain_active, benchmark_menu_accept, benchmark_preparation_error, benchmark_results_key, benchmark_route_hash,
    benchmark_title_build_id, builtin_benchmark_route_hash, install_benchmark_flight_hooks,
    install_benchmark_present_id_reader, install_benchmark_results_hooks,
    install_benchmark_session_hooks, poll_benchmark_results_keys, request_benchmark,
    request_benchmark_from, restore_after_benchmark, set_benchmark_results_silent,
    show_benchmark_results, update_benchmark_results_export,
};

#[derive(Debug, Clone)]
pub struct Script {
    pub route: crate::route::Route<std::convert::Infallible>,
    pub benchmark_flight: bool,
    pub spin: u32,
    pub look_down: u32,
    pub spin_stick: crate::route::SpinStick,
    pub aim: crate::route::Aim,
    pub weapon_wheel: Option<crate::route::Wheel>,
    pub clock: Option<crate::route::Clock>,
    /// The folder a scene's shots are written to.
    pub shots: std::path::PathBuf,
}

/// The title's rendered camera as of the last tick: position, up, right, forward, in world metres (z up).
static CAMERA: std::sync::Mutex<Option<[[f32; 3]; 4]>> = std::sync::Mutex::new(None);

/// The title's rendered camera as of the last script tick (position, up, right, forward), for frame
/// generation; `None` before the first tick, or without `display.frame_generation` or the hook.
pub fn camera() -> Option<[[f32; 3]; 4]> {
    *CAMERA.lock().unwrap_or_else(|e| e.into_inner())
}

/// The rendered camera: its coordinates, and its rotation in rotation order 2 (pitch, roll, heading; radians, as
/// SET_CAM_ROT takes them in this title), turned into its axes. `None` when a value is not finite.
fn rendered_camera(n: &Natives<'_>) -> Option<[[f32; 3]; 4]> {
    let v3 = |c: Cells| [f32::from_bits(c.0[0] as u32), f32::from_bits((c.0[0] >> 32) as u32), f32::from_bits(c.0[1] as u32)];
    let at = v3(n.call(Native::GetFinalRenderedCamCoord, &mut crate::route::tour::cells(&[]), 0, 2));
    let rot = v3(n.call(Native::GetFinalRenderedCamRot, &mut crate::route::tour::cells(&[2]), 1, 2));
    once_rot(rot);
    let [up, right, forward] = axes(rot);
    let camera = [at, up, right, forward];
    camera.as_flattened().iter().all(|v| v.is_finite()).then_some(camera)
}

fn once_rot(rot: [f32; 3]) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| tracing::info!(?rot, "frame generation: the title's first rendered camera rotation"));
}

/// Up, right and forward of a camera turned by (pitch, roll, heading) in rotation order 2: heading about z, then
/// pitch about x, then roll about y, applied to the camera's own right x, forward y and up z.
fn axes([pitch, roll, heading]: [f32; 3]) -> [[f32; 3]; 3] {
    let ((sp, cp), (sr, cr), (sh, ch)) = (pitch.sin_cos(), roll.sin_cos(), heading.sin_cos());
    let forward = [-sh * cp, ch * cp, sp];
    let right = [ch * cr - sh * sp * sr, sh * cr + ch * sp * sr, -cp * sr];
    let up = [ch * sr + sh * sp * cr, sh * sr - ch * sp * cr, cp * cr];
    [up, right, forward]
}

/// # Safety
/// `image` is the title, mapped, its imports bound, and no title thread runs yet.
pub unsafe fn install_asked(base: usize, info: &pengvin_pe::ImageInfo, sample: fn() -> u64) {
    let settings = crate::settings::settings();
    let script = settings.script.as_ref();
    let probe = geometry_probe::asked(settings, info);
    let downtown = crate::route::downtown::requested();
    crate::route::flight::configure_benchmark_probe(sample);
    let flight = (!downtown).then(crate::route::flight::asked).flatten();
    let benchmark_flight = script.is_some_and(|s| s.benchmark_flight);
    if benchmark_flight && flight.is_none() {
        crate::route::flight::abort_setup();
        return;
    }
    let tour = (!downtown && flight.is_none())
        .then(crate::route::tour::Switches::asked)
        .flatten();
    let scene = (!downtown && flight.is_none())
        .then(crate::route::scene::asked)
        .flatten();
    let menu = (!downtown && flight.is_none()).then(crate::mod_menu::requested).flatten();
    let session = !downtown && settings.benchmark_session.is_some();
    let camera = settings.frame_generation;
    // With nothing else ticking, the hook goes in held: the stub never calls in until a run is asked for.
    let held = session && flight.is_none() && tour.is_none() && scene.is_none() && menu.is_none() && !camera;
    if !downtown && flight.is_none() && tour.is_none() && scene.is_none() && menu.is_none() && !session && !camera {
        return;
    }
    let route_natives = |flight: bool| {
        downtown
            || flight
            || menu.is_some()
            || tour.as_ref().is_some_and(crate::route::tour::Switches::sets_camera)
            // A scene's weather step calls SET_WEATHER_TYPE, one of these.
            || scene.is_some()
    };
    // SAFETY: the caller's promise.
    let mut installed = unsafe {
        install(
            base,
            info,
            downtown,
            route_natives(flight.is_some() || session),
            menu.is_some(),
            flight.is_some() || session,
            camera,
            held,
            probe,
        )
    };
    let mut benchmark = session;
    if let Err(why) = &installed
        && session
        && flight.is_none()
        && !held
    {
        tracing::warn!("benchmark: off: the flight sites did not install: {why:#}");
        benchmark = false;
        // SAFETY: the caller's promise; a refused install leaves at most the StopRendering guard, which passes calls through.
        installed = unsafe {
            install(base, info, downtown, route_natives(false), menu.is_some(), false, camera, false, None)
        };
    }
    if benchmark && installed.is_ok() {
        crate::route::flight::enable_benchmark();
    }
    match installed {
        Ok(()) if downtown => crate::route::downtown::start(sample),
        Ok(()) if flight.is_some() => {
            crate::route::flight::activate();
            crate::route::flight::start(flight.expect("a flight"));
        }
        Ok(()) => {
            if let Some(tour) = tour {
                crate::route::tour::start(tour);
            }
            if let Some(scene) = scene {
                crate::route::scene::start(scene);
            }
            if let Some(dir) = menu {
                crate::mod_menu::start(dir);
            }
        }
        Err(why) => match install_loss(downtown, flight.is_some(), tour.is_some() || scene.is_some(), held, menu.is_some()) {
            InstallLoss::Flight => {
                tracing::error!("camera flight: off: script hook not installed: {why:#}");
                crate::route::lost(format_args!("script hook not installed: {why:#}"));
                if benchmark_flight {
                    crate::route::flight::abort_setup();
                }
            }
            InstallLoss::Downtown => {
                tracing::error!("bench route: off: script hook not installed: {why:#}");
                crate::route::lost(format_args!("script hook not installed: {why:#}"));
            }
            InstallLoss::Tour => {
                tracing::error!("script tour: off: script hook not installed: {why:#}");
                crate::route::lost(format_args!("script hook not installed: {why:#}"));
            }
            InstallLoss::Session => {
                tracing::error!("benchmark: off: script hook not installed: {why:#}")
            }
            InstallLoss::Menu => {
                tracing::error!("mod menu: off: script hook not installed: {why:#}")
            }
            InstallLoss::Camera => {
                tracing::warn!("frame generation: no camera for AMD: script hook not installed: {why:#}")
            }
        },
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InstallLoss {
    Flight,
    Downtown,
    Tour,
    Session,
    Menu,
    Camera,
}

/// Which failure a refused install reports, and for a flight or tour marks the run lost. A tour
/// comes before the mod menu and the benchmark session, both of which can be on at the same time:
/// a tour that lost its hook is lost whatever else was asked for.
fn install_loss(downtown: bool, flight: bool, tour: bool, session: bool, menu: bool) -> InstallLoss {
    if flight {
        InstallLoss::Flight
    } else if downtown {
        InstallLoss::Downtown
    } else if tour {
        InstallLoss::Tour
    } else if session {
        InstallLoss::Session
    } else if menu {
        InstallLoss::Menu
    } else {
        InstallLoss::Camera
    }
}

unsafe fn install(
    base: usize,
    info: &pengvin_pe::ImageInfo,
    downtown: bool,
    route_natives: bool,
    menu: bool,
    flight: bool,
    camera: bool,
    held: bool,
    probe: Option<Probe>,
) -> Result<()> {
    if info.timestamp != TIMESTAMP {
        bail!(
            "the title's PE timestamp is {}, the hook knows {TIMESTAMP} (1.0.2.1) only",
            info.timestamp
        );
    }
    // The mapped header, too.
    // SAFETY: the headers are mapped.
    let mapped = unsafe {
        let nt = ((base + 0x3c) as *const u32).read_unaligned() as usize;
        ((base + nt + 8) as *const u32).read_unaligned()
    };
    if mapped != TIMESTAMP {
        bail!("the mapped header's timestamp is {mapped}, not {TIMESTAMP}");
    }
    let size = info.size_of_image as usize;
    let (site, expected): (usize, &[u8]) = if downtown || menu {
        (SCRIPT_INTERPRET, &SCRIPT_INTERPRET_HEAD)
    } else {
        (SCRIPT_CALL, &SCRIPT_CALL_HEAD)
    };
    if [site + expected.len(), FRAME_NUMBER + 4, PLAYER_PED + 8]
        .iter()
        .any(|&end| end > size)
    {
        bail!("the image is too small for the hook's offsets");
    }
    // SAFETY: inside the mapped image.
    let head = unsafe { std::slice::from_raw_parts((base + site) as *const u8, expected.len()) };
    if head != expected {
        bail!("script entry (+{site:#x}) starts {head:02x?}, not {expected:02x?}");
    }
    let section = |name: &str| info.sections.iter().find(|s| s.name == name);
    let (Some(text), Some(pdata)) = (section(".text"), section(".pdata")) else {
        bail!("no .text or .pdata section");
    };
    let text_range = text.rva as usize..(text.rva + text.virtual_size) as usize;
    let start = std::time::Instant::now();
    // SAFETY: the image is mapped from its base to the end of `.text`.
    let bytes = unsafe { std::slice::from_raw_parts(base as *const u8, text_range.end) };
    let active = NATIVES
        .iter()
        .chain(
            DOWNTOWN_NATIVES
                .iter()
                .take(if route_natives { DOWNTOWN_NATIVES.len() } else { 0 }),
        )
        .chain(MENU_NATIVES.iter().take(if menu { MENU_NATIVES.len() } else { 0 }))
        .chain(FLIGHT_NATIVES.iter().take(if flight { FLIGHT_NATIVES.len() } else { 0 }))
        .chain(CAMERA_NATIVES.iter().take(if camera { CAMERA_NATIVES.len() } else { 0 }));
    let flight_restore = MENU_NATIVES.iter().filter(|native| {
        flight && !menu && matches!(native.0, Native::GetHeading | Native::GetWeather)
    });
    let active = active.chain(flight_restore);
    let ids: Vec<u64> = active.clone().map(|n| n.2).collect();
    let title_functions = functions(base, pdata);
    let found = find_handlers(bytes, text_range.clone(), &title_functions, &ids);
    let mut handlers = [0; TOTAL_NATIVES];
    let mut refused = Vec::new();
    for (&(native, name, _, expected), found) in active.zip(found) {
        match found {
            Ok(at) if at == expected => handlers[native as usize] = base + at,
            Ok(at) => refused.push(format!(
                "{name} found at +{at:#x}, 1.0.2.1 has it at +{expected:#x}"
            )),
            Err(why) => refused.push(format!("{name}: {why}")),
        }
    }
    if !refused.is_empty() {
        bail!("natives not found as expected: {}", refused.join("; "));
    }
    let probe = probe.and_then(|probe| {
        if !flight || !geometry_probe::matches_candidate_build(bytes, &text_range, info) {
            tracing::warn!("geometry probe: the flight or candidate build signature did not match");
            return None;
        }
        let candidate_ids = CANDIDATES.map(|(_, _, id, _)| id);
        let found = find_handlers(bytes, text_range.clone(), &title_functions, &candidate_ids);
        if !CANDIDATES
            .iter()
            .zip(&found)
            .all(|((_, _, _, expected), found)| found.as_ref() == Ok(expected))
        {
            tracing::warn!("geometry probe: the candidate handler registrations did not match: {found:?}");
            return None;
        }
        // SAFETY: this fingerprinted image is still in startup and the title cannot enter the sites.
        if let Err(error) = unsafe { geometry_probe::install_traces(base, bytes) } {
            tracing::warn!("geometry probe: could not install candidate traces: {error:#}");
            return None;
        }
        for (native, _, _, at) in CANDIDATES {
            handlers[native as usize] = base + at;
        }
        Some(std::sync::Mutex::new(probe))
    });
    if downtown || menu {
        for (rva, expected) in [
            (
                crate::route::downtown::PIN,
                [
                    0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x38,
                ],
            ),
            (
                crate::route::downtown::UNPIN,
                [
                    0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x28,
                ],
            ),
        ] {
            if !text_range.contains(&rva)
                || bytes.get(rva..rva + expected.len()) != Some(&expected)
                || title_functions
                    .binary_search_by_key(&(rva as u32), |&(begin, _)| begin)
                    .is_err()
            {
                bail!("vehicle helper +{rva:#x} is not the expected function");
            }
        }
    }
    if flight {
        for &(name, rva, expected) in &crate::route::flight::SITES {
            if !text_range.contains(&rva) || bytes.get(rva..rva + expected.len()) != Some(expected) {
                bail!("camera flight: {name} (+{rva:#x}) is not the code 1.0.2.1 has there");
            }
        }
        // SAFETY: the caller's promise; StopRendering's bytes were compared just above.
        unsafe { crate::route::flight::install_guard(base) }
            .map_err(|e| anyhow::anyhow!("camera flight: the guard on StopRendering: {e}"))?;
    }
    tracing::info!(
        "script hook: {} natives found by their ids in {} ms",
        ids.len(),
        start.elapsed().as_millis()
    );
    let tick = script_tick as extern "win64" fn(usize) as usize;
    // SAFETY: the exact moved prologue was compared above; the frame number is in `.data`.
    let stub =
        unsafe { Stub::build_with_head(base + site, base + FRAME_NUMBER, tick, expected.len())? };
    let at = stub.entry();
    if held {
        stub.hold();
        HELD.store(true, Ordering::Release);
    }
    let hook = HOOK.get_or_init(|| Hook {
        base,
        size,
        stub,
        handlers,
        downtown,
        menu,
        flight,
        camera,
        holdable: held,
        probe,
    });
    // SAFETY: no title thread runs yet (the caller's promise).
    unsafe { hook.stub.patch()? };
    tracing::info!(held, "script hook: installed at title+{site:#x} (stub at {at:#x})");
    watch(base);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::arch::x86_64::{__m128i, _mm_set_epi64x, _mm_storeu_si128};

    /// A camera's axes are orthonormal and right-handed (right × forward = up), and level at heading 0 it looks
    /// along +y with up +z.
    #[test]
    fn camera_axes() {
        assert_eq!(axes([0.0; 3]), [[0.0, 0.0, 1.0], [1.0, 0.0, 0.0], [-0.0, 1.0, 0.0]]);
        let dot = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
        let [up, right, forward] = axes([0.3, -0.2, 2.1]);
        for (a, b) in [(up, right), (up, forward), (right, forward)] {
            assert!(dot(a, b).abs() < 1e-6);
        }
        for v in [up, right, forward] {
            assert!((dot(v, v) - 1.0).abs() < 1e-6);
        }
        let cross = [right[1] * forward[2] - right[2] * forward[1], right[2] * forward[0] - right[0] * forward[2], right[0] * forward[1] - right[1] * forward[0]];
        assert!(dot(cross, up) > 0.999_999);
    }

    #[test]
    fn a_tour_that_lost_its_hook_reports_lost_whatever_else_was_asked_for() {
        use InstallLoss::*;

        let cases = [
            ("a camera flight", false, true, true, false, false, Flight),
            ("the bench route", true, false, true, false, false, Downtown),
            ("a tour with the mod menu on", false, false, true, false, true, Tour),
            ("a tour with a benchmark session", false, false, true, true, false, Tour),
            ("a benchmark session alone", false, false, false, true, false, Session),
            ("nothing but the mod menu", false, false, false, false, true, Menu),
        ];
        for (case, downtown, flight, tour, session, menu, want) in cases {
            assert_eq!(
                install_loss(downtown, flight, tour, session, menu),
                want,
                "case {case}"
            );
        }
    }

    fn handler(id: u64, short_js: bool) -> Vec<u8> {
        let mut f = vec![
            0x56, 0x57, 0x48, 0x83, 0xEC, 0x38, 0x83, 0x79, 0x10, 0x00, 0x48, 0x89, 0xCE,
        ];
        let body = [0x90u8; 20];
        let js_at = f.len();
        f.extend(if short_js {
            vec![0x78, 0]
        } else {
            vec![0x0F, 0x88, 0, 0, 0, 0]
        });
        f.extend(body);
        f.extend([0x48, 0x83, 0xC4, 0x38, 0x5F, 0x5E, 0xC3]);
        let id_at = f.len();
        let rel = id_at - (js_at + if short_js { 2 } else { 6 });
        if short_js {
            f[js_at + 1] = rel as u8;
        } else {
            f[js_at + 2..js_at + 6].copy_from_slice(&(rel as u32).to_le_bytes());
        }
        f.extend([0x48, 0x8B, 0x06, 0x48, 0xB9]);
        f.extend(id.to_le_bytes());
        f.extend([0x48, 0x89, 0x08, 0xEB, 0x00, 0xCC, 0xCC, 0xCC]);
        f
    }

    #[test]
    fn handlers_are_found_by_their_ids_once_and_in_shape() {
        let mut image = vec![0xCCu8; 0x400];
        let mut functions = Vec::new();
        let mut place = |image: &mut Vec<u8>, code: Vec<u8>| {
            let at = image.len();
            image.extend(&code);
            image.resize(image.len().next_multiple_of(16), 0xCC);
            functions.push((at as u32, (at + code.len()) as u32));
            at
        };
        let a = place(&mut image, handler(0x1111_2222_3333_4444, true));
        let b = place(&mut image, handler(0x5555_6666_7777_8888, false));
        let mut bare = vec![
            0x56, 0x48, 0x83, 0xEC, 0x20, 0x83, 0x79, 0x10, 0x00, 0x78, 0,
        ];
        bare.extend([0x90u8; 8]);
        bare.extend([0x48, 0x83, 0xC4, 0x20, 0x5E, 0xC3]);
        bare[10] = (bare.len() - 11) as u8;
        bare.extend([0x48, 0x8B, 0x01, 0x48, 0xB9]);
        bare.extend(0xDDDD_u64.to_le_bytes());
        bare.extend([0x48, 0x89, 0x08, 0xEB, 0x00]);
        let c = place(&mut image, bare);
        place(&mut image, handler(0x9999, true));
        place(&mut image, handler(0x9999, true));
        let mut other = handler(0xAAAA, true);
        other[6] = 0x90;
        place(&mut image, other);
        let loose = image.len();
        image.extend(handler(0xBBBB, true));
        let _ = loose;
        image.resize(image.len() + 0x40, 0xCC);
        let text = 0x400..image.len();
        let ids = [
            0x1111_2222_3333_4444,
            0x5555_6666_7777_8888,
            0x9999,
            0xAAAA,
            0xBBBB,
            0xCCCC,
            0xDDDD,
        ];
        let found = find_handlers(&image, text, &functions, &ids);
        assert_eq!(found[0], Ok(a));
        assert_eq!(found[1], Ok(b));
        assert!(
            found[2]
                .as_ref()
                .is_err_and(|e| e.contains("found 2 times")),
            "{found:?}"
        );
        assert!(
            found[3]
                .as_ref()
                .is_err_and(|e| e.contains("does not start")),
            "{found:?}"
        );
        assert!(
            found[4]
                .as_ref()
                .is_err_and(|e| e.contains("in no function")),
            "{found:?}"
        );
        assert!(
            found[5]
                .as_ref()
                .is_err_and(|e| e.contains("found 0 times")),
            "{found:?}"
        );
        assert_eq!(found[6], Ok(c));
    }
    #[test]
    fn the_stub_ticks_on_a_new_frame_with_the_callers_rcx_and_goes_straight_on_otherwise() {
        static FRAME: AtomicU32 = AtomicU32::new(0);
        static TICKS: AtomicU32 = AtomicU32::new(0);
        static ARG: AtomicUsize = AtomicUsize::new(0);
        static STUB: AtomicUsize = AtomicUsize::new(0);
        extern "win64" fn tick(arg: usize) {
            TICKS.fetch_add(1, Ordering::Relaxed);
            ARG.store(arg, Ordering::Relaxed);
            let last = (STUB.load(Ordering::Relaxed) + PAGE + D_LAST_FRAME) as *mut u32;
            // SAFETY: the stub's data page, which lives for the process.
            unsafe { AtomicU32::from_ptr(last) }.store(FRAME.load(Ordering::Relaxed), Ordering::Relaxed);
        }
        let mut body = vec![0x90u8; 14];
        body.push(0xc3);
        let target = pengvin_linux::mem::code(&body).unwrap().as_ptr() as usize;
        // SAFETY: the 14 bytes are whole nops; the frame cell and `tick` live as long as the stub.
        let stub = unsafe { Stub::build_with_head(target, FRAME.as_ptr() as usize, tick as *const () as usize, 14) }.unwrap();
        STUB.store(stub.entry(), Ordering::Relaxed);
        // SAFETY: the stub is win64 code that ends in the `ret` above.
        let call: extern "win64" fn(usize) = unsafe { std::mem::transmute(stub.entry()) };
        let ticks = || TICKS.load(Ordering::Relaxed);

        FRAME.store(5, Ordering::Relaxed);
        call(0x1234);
        assert_eq!((ticks(), ARG.load(Ordering::Relaxed)), (1, 0x1234), "a new frame ticks, with the caller's rcx");
        call(0x5678);
        assert_eq!(ticks(), 1, "the same frame goes straight on");
        FRAME.store(6, Ordering::Relaxed);
        call(0x9abc);
        assert_eq!((ticks(), ARG.load(Ordering::Relaxed)), (2, 0x9abc), "the next frame ticks again");
        stub.hold();
        FRAME.store(7, Ordering::Relaxed);
        call(1);
        call(2);
        assert_eq!(ticks(), 2, "held: no more ticks");
        stub.release(FRAME.as_ptr() as usize);
        call(3);
        assert_eq!((ticks(), ARG.load(Ordering::Relaxed)), (3, 3), "released: the held frame ticks");
        call(4);
        assert_eq!(ticks(), 3, "released: the same frame goes straight on");
    }

    static TICKS: AtomicU32 = AtomicU32::new(0);
    static TICK_ARG: AtomicUsize = AtomicUsize::new(0);
    static IN_STUB: [AtomicUsize; 2] = [AtomicUsize::new(0), AtomicUsize::new(0)];
    static UNWOUND: [AtomicUsize; 2] = [AtomicUsize::new(0), AtomicUsize::new(0)];

    /// Rust's frames have no Windows unwind data, so the walk starts at the stub's.
    #[unsafe(naked)]
    extern "win64" fn noting_tick(_thread: usize) {
        std::arch::naked_asm!(
            "mov rax, [rsp]",
            "mov [rip + {at}], rax",
            "lea rax, [rsp + 8]",
            "mov [rip + {at} + 8], rax",
            "jmp {tick}",
            at = sym IN_STUB,
            tick = sym test_tick,
        )
    }

    extern "win64" fn test_tick(thread: usize) {
        use crate::seh::unwind::{Process, virtual_unwind};
        TICKS.fetch_add(1, Ordering::SeqCst);
        TICK_ARG.store(thread, Ordering::SeqCst);
        let mut context = crate::seh::Context { rip: IN_STUB[0].load(Ordering::SeqCst) as u64, ..Default::default() };
        context.gpr[4] = IN_STUB[1].load(Ordering::SeqCst) as u64;
        let mut base = 0;
        let entry = crate::seh::table::lookup(context.rip, &mut base);
        let mut unwound = [0, 0];
        // SAFETY: a table's entry, which stays while it is registered, or null.
        if let Some(function) = unsafe { entry.as_ref() } {
            let (pc, memory) = (context.rip, Process::new());
            // SAFETY: the entry of the table holding `pc`, and our own stack.
            let step = unsafe { virtual_unwind(0, base, pc, function, &mut context, None, &memory) };
            if step.is_ok() {
                unwound = [context.rsp() as usize, context.rip as usize];
            }
        }
        UNWOUND[0].store(unwound[0], Ordering::SeqCst);
        UNWOUND[1].store(unwound[1], Ordering::SeqCst);
        // SAFETY: only volatile registers are written, all declared.
        unsafe {
            std::arch::asm!(
                "mov rax, -1", "mov rcx, -1", "mov rdx, -1", "mov r8, -1", "mov r9, -1", "mov r10, -1", "mov r11, -1",
                "pcmpeqd xmm0, xmm0", "pcmpeqd xmm1, xmm1", "pcmpeqd xmm2, xmm2", "pcmpeqd xmm3, xmm3", "pcmpeqd xmm4, xmm4", "pcmpeqd xmm5, xmm5",
                "cmp rax, rax",
                out("rax") _, out("rcx") _, out("rdx") _, out("r8") _, out("r9") _, out("r10") _, out("r11") _,
                out("xmm0") _, out("xmm1") _, out("xmm2") _, out("xmm3") _, out("xmm4") _, out("xmm5") _,
            );
        }
    }

    #[test]
    fn the_stub_keeps_registers_and_unwinds_to_the_caller() {
        let mut f = SCRIPT_CALL_HEAD.to_vec();
        f.extend([
            0x49, 0x89, 0x09, 0x49, 0x89, 0x51, 0x08, 0x4D, 0x89, 0x41, 0x10,
        ]);
        f.extend([
            0x48, 0x8B, 0x84, 0x24, 0x90, 0, 0, 0, 0x49, 0x89, 0x41, 0x18,
        ]);
        f.extend([
            0x48, 0x8B, 0x84, 0x24, 0x98, 0, 0, 0, 0x49, 0x89, 0x41, 0x20,
        ]);
        for (n, modrm) in [0x41u8, 0x49, 0x51, 0x59, 0x61, 0x69]
            .into_iter()
            .enumerate()
        {
            f.extend([0x41, 0x0F, 0x11, modrm, 0x28 + 0x10 * n as u8]);
        }
        f.extend([
            0x4D, 0x89, 0x91, 0x88, 0, 0, 0, 0x4D, 0x89, 0x99, 0x90, 0, 0, 0,
        ]);
        f.extend([
            0x48, 0x83, 0xC4, 0x30, 0x5B, 0x5D, 0x5F, 0x5E, 0x41, 0x5C, 0x41, 0x5E, 0x41, 0x5F,
            0xC3,
        ]);
        let target = pengvin_linux::mem::code(&f).unwrap().as_ptr() as usize;
        let frame = Box::leak(Box::new(AtomicU32::new(7)));
        // SAFETY: the function's first 14 bytes are the prologue; the cell lives forever.
        let stub = unsafe {
            Stub::build_with_head(
                target,
                frame.as_ptr() as usize,
                noting_tick as extern "win64" fn(usize) as usize,
                SCRIPT_CALL_HEAD.len(),
            )
            .unwrap()
        };
        // SAFETY: nothing runs the function meanwhile.
        unsafe { stub.patch().unwrap() };

        let call = |out: &mut [u64; 0x98 / 8], record: &mut [usize; 2]| {
            let regs: [u64; 6] = [0x1111, 0x2222, 0x3333, 0x5555, 0x6666, 0xAAAA];
            // SAFETY: SSE2 is x86-64's baseline.
            let x: [__m128i; 6] = std::array::from_fn(|n| unsafe {
                _mm_set_epi64x(0x100 + n as i64, 0x200 + n as i64)
            });
            // SAFETY: calls the hooked function with the win64 convention: four registers, two
            // stack arguments above the 32 bytes of home space; everything volatile clobbered.
            unsafe {
                std::arch::asm!(
                    "sub rsp, 0x30",
                    "mov [rsp+0x20], rdi",
                    "mov [rsp+0x28], r13",
                    "mov [rsi], rsp",
                    "lea rax, [rip + 2f]",
                    "mov [rsi+8], rax",
                    "call r12",
                    "2:",
                    "add rsp, 0x30",
                    in("r12") target, in("rsi") record.as_mut_ptr(), in("rdi") regs[3], in("r13") regs[4],
                    in("rcx") regs[0], in("rdx") regs[1], in("r8") regs[2], in("r9") out.as_mut_ptr(),
                    in("r10") regs[5], in("r11") regs[5] + 1,
                    in("xmm0") x[0], in("xmm1") x[1], in("xmm2") x[2], in("xmm3") x[3], in("xmm4") x[4], in("xmm5") x[5],
                    clobber_abi("win64"),
                );
            }
            assert_eq!(out[..5], regs[..5]);
            for (n, x) in x.iter().enumerate() {
                let mut want = [0u64; 2];
                // SAFETY: a 16-byte store into our array.
                unsafe { _mm_storeu_si128(want.as_mut_ptr().cast(), *x) };
                assert_eq!(out[5 + 2 * n..7 + 2 * n], want, "xmm{n}");
            }
            assert_eq!(out[0x88 / 8..], [regs[5], regs[5] + 1], "r10, r11");
        };
        let mut out = [0u64; 0x98 / 8];
        let mut record = [0usize; 2];
        call(&mut out, &mut record);
        assert_eq!(TICKS.load(Ordering::SeqCst), 1, "a new frame: one tick");
        assert_eq!(
            TICK_ARG.load(Ordering::SeqCst),
            0x1111,
            "the tick has the call's rcx"
        );
        assert_eq!(
            UNWOUND[0].load(Ordering::SeqCst),
            record[0],
            "unwound to the caller's stack pointer"
        );
        assert_eq!(
            UNWOUND[1].load(Ordering::SeqCst),
            record[1],
            "unwound to the caller's return address"
        );
        stub.last_frame().store(7, Ordering::SeqCst);
        call(&mut out, &mut record);
        assert_eq!(TICKS.load(Ordering::SeqCst), 1, "the same frame: no tick");
        frame.store(8, Ordering::SeqCst);
        call(&mut out, &mut record);
        assert_eq!(TICKS.load(Ordering::SeqCst), 2, "the next frame: a tick");
        stub.hold();
        frame.store(9, Ordering::SeqCst);
        call(&mut out, &mut record);
        assert_eq!(TICKS.load(Ordering::SeqCst), 2, "held: no more ticks");
    }
}
