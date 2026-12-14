use crate::title_read::read as read_title;

const CASH_ITEM: u32 = 0x7C40_7083;
const WALLET_BUCKET: u32 = 0x96F2_DE61;
const LIMIT: i64 = 20_000;

type Lookup = extern "win64" fn(u64, u16, u32, u32) -> u64;

#[repr(C, align(16))]
struct Callback {
    data: *mut CashLookup,
    padding: [u64; 9],
    invoke: extern "win64" fn(*const *mut CashLookup, u64, u32) -> u32,
    copy: usize,
    destroy: usize,
}

struct CashLookup {
    lookup: Lookup,
    item: Option<u64>,
}

fn read<const N: usize>(at: u64) -> Option<[u8; N]> {
    let mut bytes = [0; N];
    read_title(at, &mut bytes).then_some(bytes)
}

extern "win64" fn find_cash(data: *const *mut CashLookup, element: u64, variant: u32) -> u32 {
    // SAFETY: the title passes the address of the callback payload we set below.
    let scan = unsafe { &mut **data };
    let Some(list) = read(element + 8).map(u64::from_le_bytes) else {
        return 1;
    };
    let Some(count) = read(element + 16).map(u16::from_le_bytes) else {
        return 1;
    };
    if list != 0 && count != 0 {
        let item = (scan.lookup)(list, count, CASH_ITEM, variant);
        if item != 0 {
            scan.item = Some(item);
            return 0;
        }
    }
    1
}

fn verify(base: usize) -> bool {
    [
        (0x50A_B0D0, [0x48, 0x83, 0xec, 0x28, 0xe8, 0x17, 0x00, 0x00]),
        (0x012_9270, [0x48, 0x89, 0xd0, 0x48, 0x85, 0xd2, 0x74, 0x0a]),
        (0x333_8D40, [0x56, 0x48, 0x8b, 0x05, 0x58, 0xe8, 0x87, 0x07]),
        (0x2EB_7360, [0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x81, 0xec]),
        (0x2EB_6CA0, [0x56, 0x57, 0x66, 0x85, 0xd2, 0x74, 0x6d, 0x0f]),
        (0x08D_04C0, [0x48, 0x85, 0xc9, 0x74, 0x08, 0xc5, 0xf8, 0x10]),
        (0x000_4380, [0xc3, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc]),
        (0x0B7_C9E0, [0x48, 0x83, 0xec, 0x28, 0x48, 0x8b, 0x05, 0x4d]),
    ]
    .into_iter()
    .all(|(rva, bytes)| read((base + rva) as u64) == Some(bytes))
}

pub(crate) fn add(base: usize, amount: i64) -> Result<(i64, i64), &'static str> {
    if !verify(base) {
        return Err("Wallet unsupported on this build");
    }
    let player = read(base as u64 + 0xAB5_6E38)
        .map(u64::from_le_bytes)
        .filter(|&address| address != 0)
        .ok_or("Wallet player unavailable")?;
    let handle = read(player + 0x9c)
        .map(u32::from_le_bytes)
        .filter(|&handle| handle != 0)
        .ok_or("Wallet owner handle unavailable")?;
    // SAFETY: verified entry points on the supported build, running in the title's script context.
    let (ped, ready, definition, walk, lookup, balance) = unsafe {
        let entity: extern "win64" fn(u32) -> u64 = std::mem::transmute(base + 0x50A_B0D0);
        let ready: extern "win64" fn(u32, u64) -> u32 = std::mem::transmute(base + 0x012_9270);
        let definition: extern "win64" fn(u32) -> u64 = std::mem::transmute(base + 0x333_8D40);
        let walk: extern "win64" fn(u64, u64, *mut Callback) =
            std::mem::transmute(base + 0x2EB_7360);
        let lookup: Lookup = std::mem::transmute(base + 0x2EB_6CA0);
        let balance: extern "win64" fn() -> i64 = std::mem::transmute(base + 0x0B7_C9E0);
        (entity(handle), ready, definition, walk, lookup, balance)
    };
    if ped == 0 {
        return Err("Wallet owner handle did not resolve");
    }
    let before = balance();
    if before < 1 {
        return Err("Wallet has no cash item");
    }
    if before >= LIMIT {
        return Err("Wallet is full");
    }
    let id = read(ped + 0xc)
        .map(u32::from_le_bytes)
        .ok_or("Wallet owner data unreadable")?;
    let storage = read(ped + 0x10)
        .map(u64::from_le_bytes)
        .ok_or("Wallet owner data unreadable")?;
    if ready(id, storage) == 0 {
        return Err("Wallet inventory is still loading");
    }
    let currency = definition(WALLET_BUCKET);
    if currency == 0 {
        return Err("Wallet unavailable");
    }
    let mut scan = CashLookup { lookup, item: None };
    let mut callback = Callback {
        data: &mut scan,
        padding: [0; 9],
        invoke: find_cash,
        copy: base + 0x08D_04C0,
        destroy: base + 0x000_4380,
    };
    walk(ped, currency, &mut callback);
    let item = scan.item.ok_or("Wallet has no cash item")?;
    let def = read(item + 0x38)
        .map(u64::from_le_bytes)
        .ok_or("Wallet item unavailable")?;
    if read(def + 8).map(u32::from_le_bytes) != Some(CASH_ITEM) {
        return Err("Wallet item validation failed");
    }
    let quantity = read(item + 0x18)
        .map(i64::from_le_bytes)
        .ok_or("Wallet item unavailable")?;
    if !(0..=before).contains(&quantity) {
        return Err("Wallet balance validation failed");
    }
    let expected = (before + amount).min(LIMIT);
    let updated = quantity + expected - before;
    let address = (item + 0x18) as usize;
    let written = pengvin_linux::mem::transact(|table| {
        use pengvin_linux::mem::{Access, State};
        let Some(info) = table.query(address) else {
            return false;
        };
        if !address.is_multiple_of(8)
            || address + 8 > info.run.end
            || info.state != State::Committed
            || !matches!(info.access, Access::ReadWrite | Access::ReadWriteExecute)
        {
            return false;
        }
        let mut observed = quantity;
        // SAFETY: this is the aligned quantity of the live, checked cash item.
        // The mapping stays writable under the table lock. A title write between
        // the earlier read and this instruction makes the comparison fail.
        unsafe {
            std::arch::asm!(
                "lock cmpxchg qword ptr [{address}], {updated}",
                address = in(reg) address,
                updated = in(reg) updated,
                inout("rax") observed,
                options(nostack),
            );
        }
        observed == quantity
    });
    if !written {
        return Err("Wallet write failed");
    }
    let after = balance();
    if after != expected {
        tracing::warn!(
            before,
            expected,
            after,
            "mod menu: wallet balance differed after write"
        );
        return Err("Wallet change unconfirmed");
    }
    Ok((before, after))
}
