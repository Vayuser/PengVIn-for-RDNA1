pub(crate) fn prefixes(width: u32, height: u32, mips: u32, element_bytes: u32, block: u64) -> Option<Vec<u64>> {
    if !matches!(block, 0x1000 | 0x1_0000 | 0x4_0000) || !element_bytes.is_power_of_two() || element_bytes > 16 || mips == 0 {
        return None;
    }
    let (b, e) = (block.trailing_zeros(), element_bytes.trailing_zeros());
    let block_width = 1u64 << (b / 2 - e / 2);
    let block_height = 1u64 << (b / 2 - e / 2 - (e & 1));
    let (tail_width, tail_height) = (block_width / 2, block_height);
    let most_in_tail = if b <= 11 { 1 + (1 << (b - 9)) } else { b - 4 };
    let extent = |side: u32, level: u32| (u64::from(side.max(1)) + (1u64 << level) - 1) >> level;
    let mut sizes = Vec::new();
    let mut tail = 0;
    for level in 0..mips {
        let (w, h) = (extent(width, level), extent(height, level));
        if mips > 1 && w <= tail_width && h <= tail_height && mips - level <= most_in_tail {
            tail = block;
            break;
        }
        sizes.push(w.next_multiple_of(block_width) * h.next_multiple_of(block_height) * u64::from(element_bytes));
    }
    let mut from = vec![tail; mips as usize];
    from.push(0);
    let mut held = tail;
    for (level, size) in sizes.iter().enumerate().rev() {
        held += size;
        from[level] = held;
    }
    Some(from)
}
