use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::LazyLock;
use pengvin_probe::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::d3d12x::backend::{self, VkCommandBuffer, VkCommandPool};

const IDLE: Duration = Duration::from_secs(5);

#[derive(Default)]
struct Stock {
    pools: HashMap<VkCommandBuffer, VkCommandPool>,
    free: BTreeMap<u32, VecDeque<(VkCommandBuffer, Instant)>>,
}

static STOCK: LazyLock<Mutex<Stock>> = LazyLock::new(Mutex::default);

fn stock() -> MutexGuard<'static, Stock> {
    STOCK.lock().unwrap_or_else(|e| e.into_inner())
}

pub(super) fn take(family: u32) -> Option<VkCommandBuffer> {
    if let Some((cmd, _)) = stock().free.get_mut(&family).and_then(VecDeque::pop_back) {
        return Some(cmd);
    }
    let vk = backend::get()?;
    let pool = vk.create_family_pool(family)?;
    let Some(cmd) = vk.allocate_command_buffer(pool, false) else {
        vk.destroy_command_pool(pool);
        return None;
    };
    stock().pools.insert(cmd, pool);
    Some(cmd)
}

pub(super) fn give(family: u32, cmds: Vec<VkCommandBuffer>) {
    let Some(vk) = backend::get() else {
        return;
    };
    let pools: Vec<VkCommandPool> = {
        let s = stock();
        cmds.iter().filter_map(|cmd| s.pools.get(cmd).copied()).collect()
    };
    for pool in pools {
        let _ = vk.reset_command_pool(pool);
    }
    let now = Instant::now();
    let idle = {
        let mut s = stock();
        let free = s.free.entry(family).or_default();
        free.extend(cmds.into_iter().map(|cmd| (cmd, now)));
        let idle = free.pop_front_if(|&mut (_, since)| now.saturating_duration_since(since) >= IDLE).map(|(cmd, _)| cmd);
        idle.and_then(|cmd| s.pools.remove(&cmd))
    };
    if let Some(pool) = idle {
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
