#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::{c_char, c_void};

use super::xasync::{self, AsyncBlock, E_ABORT};
use super::xgameruntime::{
    Guid, HRESULT, Interface, Methods, Object, S_OK, add_ref, missing, put, text,
};

pub(crate) const PROVIDER: Guid = Guid::new(
    0xdfcd_4649,
    0x4ff8,
    0x4043,
    [0xba, 0x07, 0x35, 0xd6, 0x07, 0xdf, 0x98, 0xb0],
);
/// As the title (2026) asks for it; the slots it calls (0x38, 0x40, 0x88-0x98) take the public API's arguments in the 2020 order.
pub(crate) const IID_2026: Guid = Guid::new(
    0xeaf6_69df,
    0x5542,
    0x4590,
    [0x99, 0xa3, 0x8d, 0xc0, 0x61, 0xf8, 0x37, 0xcc],
);

pub(crate) static OBJECT: Object = Object::new("game ui", &VTABLE);
pub(crate) const INTERFACES: &[Interface] = &[(PROVIDER, IID_2026, &OBJECT)];

type This = *const Object;

extern "win64" fn missing_void(_: This) {}

static PROFILE: u8 = 0;
static TEXT: u8 = 0;

extern "win64" fn profile_card_async(
    _: This,
    block: *mut AsyncBlock,
    _user: *const c_void,
    xuid: u64,
) -> HRESULT {
    tracing::info!(xuid, "profile card: nothing to show");
    xasync::finished(block, (&raw const PROFILE).cast(), S_OK)
}
extern "win64" fn profile_card_result(_: This, block: *mut AsyncBlock) -> HRESULT {
    let none = std::ptr::null_mut();
    xasync::XAsyncGetResult(block, (&raw const PROFILE).cast(), 0, none, none.cast())
}

/// The title treats `E_ABORT` as cancelled and goes on; any
/// other failure as an error.
extern "win64" fn text_entry_async(
    _: This,
    block: *mut AsyncBlock,
    title: *const c_char,
    description: *const c_char,
    default: *const c_char,
    scope: u32,
    max_length: u32,
) -> HRESULT {
    let [title, description, default] =
        [title, description, default].map(|t| text(t).unwrap_or_default());
    let max_length = max_length_for(scope, max_length);
    tracing::info!(title, description, max_length, "text entry");
    xasync::pending_with(block, (&raw const TEXT).cast(), move || {
        match ask(&title, &description, &default, max_length) {
            Some(typed) => {
                tracing::info!(length = typed.chars().count(), "text entry: done");
                let mut bytes = limit(&typed, max_length).into_bytes();
                bytes.push(0);
                Ok(bytes)
            }
            None => {
                tracing::info!("text entry: cancelled");
                Err(E_ABORT)
            }
        }
    })
}
extern "win64" fn text_entry_size(_: This, block: *mut AsyncBlock, out: *mut u32) -> HRESULT {
    let mut size = 0;
    let hr = xasync::XAsyncGetResultSize(block, &mut size);
    if hr < 0 {
        return hr;
    }
    put(out, size as u32)
}
extern "win64" fn text_entry_result(
    _: This,
    block: *mut AsyncBlock,
    size: u32,
    buffer: *mut c_char,
    used: *mut u32,
) -> HRESULT {
    let mut written = 0;
    let identity = (&raw const TEXT).cast();
    let hr = xasync::XAsyncGetResult(block, identity, size as usize, buffer.cast(), &mut written);
    if hr < 0 || used.is_null() {
        return hr;
    }
    put(used, written as u32)
}

const MAX_LENGTH: u32 = 1024;
const PASSWORD: u32 = 31;

/// The title's limit, at most 1024; 1024 for 0 and for a password.
fn max_length_for(scope: u32, max: u32) -> u32 {
    if max == 0 || scope == PASSWORD {
        MAX_LENGTH
    } else {
        max.min(MAX_LENGTH)
    }
}

fn limit(typed: &str, max: u32) -> String {
    typed.chars().take(max as usize).collect()
}

#[cfg(not(test))]
fn ask(title: &str, description: &str, default: &str, max: u32) -> Option<String> {
    let asked = crate::settings::TextEntry {
        heading: title.to_owned(),
        description: description.to_owned(),
        default: default.to_owned(),
        max,
    };
    (crate::settings::settings().text_entry)(&asked)
}

#[cfg(test)]
fn ask(title: &str, _: &str, default: &str, _: u32) -> Option<String> {
    title.starts_with("Type").then(|| format!("{default}typed"))
}

static VTABLE: Methods<59> = Methods([
    missing::<0> as *const (),
    add_ref as *const (),
    add_ref as *const (),
    missing::<3> as *const (),        // 0x18 message dialog
    missing::<4> as *const (),        // 0x20
    missing::<5> as *const (),        // 0x28 send invite
    missing::<6> as *const (),        // 0x30
    profile_card_async as *const (),  // 0x38
    profile_card_result as *const (), // 0x40
    missing::<9> as *const (),        // 0x48 achievements
    missing::<10> as *const (),       // 0x50
    missing::<11> as *const (),       // 0x58 player picker
    missing::<12> as *const (),       // 0x60
    missing::<13> as *const (),       // 0x68
    missing::<14> as *const (),       // 0x70 error dialog
    missing::<15> as *const (),       // 0x78
    missing::<16> as *const (),       // 0x80 notification position
    text_entry_async as *const (),    // 0x88
    text_entry_size as *const (),     // 0x90
    text_entry_result as *const (),   // 0x98
    missing::<20> as *const (),
    missing::<21> as *const (),
    missing::<22> as *const (),
    missing::<23> as *const (),
    missing::<24> as *const (),
    missing::<25> as *const (),
    missing::<26> as *const (),
    missing::<27> as *const (),
    missing::<28> as *const (),
    missing::<29> as *const (),
    missing::<30> as *const (),
    missing::<31> as *const (),
    missing::<32> as *const (),
    missing::<33> as *const (),
    missing::<34> as *const (),
    missing_void as *const (), // XGameUiTextEntryClose returns void
    missing::<36> as *const (),
    missing::<37> as *const (),
    missing::<38> as *const (),
    missing::<39> as *const (),
    missing::<40> as *const (),
    missing::<41> as *const (),
    missing::<42> as *const (),
    missing::<43> as *const (),
    missing::<44> as *const (),
    missing::<45> as *const (),
    missing::<46> as *const (),
    missing::<47> as *const (),
    missing::<48> as *const (),
    missing::<49> as *const (),
    missing::<50> as *const (),
    missing::<51> as *const (),
    missing::<52> as *const (),
    missing::<53> as *const (),
    missing::<54> as *const (),
    missing::<55> as *const (),
    missing::<56> as *const (),
    missing::<57> as *const (),
    missing::<58> as *const (),
]);
