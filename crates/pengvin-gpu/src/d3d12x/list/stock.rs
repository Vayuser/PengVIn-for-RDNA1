use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{LazyLock, OnceLock};
use pengvin_probe::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::d3d12x::backend::{self, VkCommandBuffer, VkCommandPool};

const MAX_PENDING: usize = 512;
const IDLE: Duration = Duration::from_secs(5);

#[derive(Default)]
struct Stock {
    pools: HashMap<VkCommandBuffer, VkCommandPool>,
    free: BTreeMap<u32, VecDeque<(VkCommandBuffer, Instant)>>,
    used: Vec<(u32, VkCommandBuffer)>,
    stopping: bool,
    worker: Option<std::thread::JoinHandle<()>>,
}

static STOCK: LazyLock<Mutex<Stock>> = LazyLock::new(Mutex::default);
static USED: Condvar = Condvar::new();
static RESETTER: OnceLock<bool> = OnceLock::new();

fn stock() -> MutexGuard<'static, Stock> {
    STOCK.lock().unwrap_or_else(|e| e.into_inner())
}

pub(super) fn take(family: u32) -> Option<VkCommandBuffer> {
    let pending = {
        let mut s = stock();
        if let Some((cmd, _)) = s.free.get_mut(&family).and_then(VecDeque::pop_back) {
            return Some(cmd);
        }
        s.used.iter().rposition(|&(f, _)| f == family).and_then(|i| {
            let (_, cmd) = s.used.swap_remove(i);
            s.pools.get(&cmd).copied().map(|pool| (cmd, pool))
        })
    };
    let vk = backend::get()?;
    if let Some((cmd, pool)) = pending {
        if vk.reset_command_pool(pool) {
            return Some(cmd);
        }
        destroy(&[cmd]);
    }
    let pool = vk.create_family_pool(family)?;
    let Some(cmd) = vk.allocate_command_buffer(pool, false) else {
        vk.destroy_command_pool(pool);
        return None;
    };
    stock().pools.insert(cmd, pool);
    Some(cmd)
}

pub(super) fn give(family: u32, cmds: Vec<VkCommandBuffer>) {
    if cmds.is_empty() {
        return;
    }
    if resetter() {
        let mut s = stock();
        if s.stopping {
            return;
        }
        if s.used.len() + cmds.len() <= MAX_PENDING {
            let wake = s.used.is_empty();
            s.used.extend(cmds.into_iter().map(|cmd| (family, cmd)));
            drop(s);
            if wake {
                USED.notify_one();
            }
            return;
        }
    }
    let mut batch = Vec::with_capacity(cmds.len());
    let s = stock();
    batch.extend(cmds.into_iter().filter_map(|cmd| s.pools.get(&cmd).map(|&pool| (family, cmd, pool))));
    drop(s);
    reset(&mut batch);
}

fn resetter() -> bool {
    *RESETTER.get_or_init(|| {
        match pengvin_linux::thread::spawn(pengvin_linux::thread::Class::Io, "list resets", 0, resetting) {
            Ok(worker) => {
                stock().worker = Some(worker);
                unsafe { libc::atexit(stop) };
                true
            }
            Err(error) => {
                tracing::error!(%error, "could not start the command buffer resetter: lists reset theirs on the title's thread");
                false
            }
        }
    })
}

extern "C" fn stop() {
    let worker = {
        let mut s = stock();
        s.stopping = true;
        s.worker.take()
    };
    USED.notify_one();
    if let Some(worker) = worker {
        let _ = worker.join();
    }
}

fn resetting() {
    crate::topology::pin_background_worker();
    let mut batch: Vec<(u32, VkCommandBuffer, VkCommandPool)> = Vec::new();
    loop {
        {
            let mut guard = stock();
            while !guard.stopping && guard.used.is_empty() {
                guard = USED.wait(guard).unwrap_or_else(|e| e.into_inner());
            }
            if guard.stopping {
                return;
            }
            let s = &mut *guard;
            batch.extend(s.used.drain(..).filter_map(|(family, cmd)| s.pools.get(&cmd).map(|&pool| (family, cmd, pool))));
        }
        reset(&mut batch);
    }
}

fn reset(batch: &mut Vec<(u32, VkCommandBuffer, VkCommandPool)>) {
    let Some(vk) = backend::get() else {
        batch.clear();
        return;
    };
    batch.retain(|&(_, cmd, pool)| {
        if vk.reset_command_pool(pool) {
            return true;
        }
        destroy(&[cmd]);
        false
    });
    let now = Instant::now();
    let mut idle = Vec::new();
    {
        let mut guard = stock();
        let s = &mut *guard;
        for (family, cmd, _) in batch.drain(..) {
            s.free.entry(family).or_default().push_back((cmd, now));
        }
        for free in s.free.values_mut() {
            while let Some((cmd, _)) = free.pop_front_if(|&mut (_, since)| now.saturating_duration_since(since) >= IDLE) {
                idle.extend(s.pools.remove(&cmd));
            }
        }
    }
    for pool in idle {
        vk.destroy_command_pool(pool);
    }
}

pub(super) fn destroy(cmds: &[VkCommandBuffer]) {
    let pools: Vec<VkCommandPool> = {
        let mut s = stock();
        cmds.iter().filter_map(|cmd| s.pools.remove(cmd)).collect()
    };
    if let Some(vk) = backend::get() {
        for pool in pools {
            vk.destroy_command_pool(pool);
        }
    }
}
