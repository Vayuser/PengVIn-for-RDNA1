
use super::builder::SpirvBuilder;
use super::ops::*;

pub const TABLE_ENTRIES: u32 = 32;

/// The host top-level structure for the console one at `console_va` (a u64), from the table at
/// `table`: whether the table has it, and the structure (only to be used where it has; a query on
/// a structure the table does not have is undefined).
pub fn tlas_for(b: &mut SpirvBuilder, table: u64, console_va: u32) -> (u32, u32) {
    let u64_ty = b.ty_u64();
    let bool_ty = b.ty_bool();
    let block = b.ty_phys_buf_block(u64_ty, 8);
    let block_ptr = b.ty_ptr(SC_PHYSICAL_STORAGE_BUFFER, block);
    let word_ptr = b.ty_ptr(SC_PHYSICAL_STORAGE_BUFFER, u64_ty);
    let zero32 = b.const_u32(0);
    let zero64 = b.const_u64(0);
    let mut found = b.const_bool(false);
    let mut address = zero64;
    for k in 0..u64::from(TABLE_ENTRIES) {
        let read = |b: &mut SpirvBuilder, at: u64| {
            let at = b.const_u64(at);
            let base = b.emit_res(OP_CONVERT_U_TO_PTR, block_ptr, &[at]);
            let ptr = b.access_chain(word_ptr, base, &[zero32]);
            b.load_aligned(u64_ty, ptr, 8)
        };
        let va = read(b, table + 16 * k);
        let host = read(b, table + 16 * k + 8);
        let same = b.emit_res(OP_I_EQUAL, bool_ty, &[va, console_va]);
        let live = b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[host, zero64]);
        let here = b.emit_res(OP_LOGICAL_AND, bool_ty, &[same, live]);
        address = b.select(u64_ty, here, host, address);
        found = b.emit_res(OP_LOGICAL_OR, bool_ty, &[found, here]);
    }
    let structure = b.acceleration_structure_at(address);
    (found, structure)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::process::{Command, Stdio};

    #[test]
    fn a_ray_query_on_the_host_structure_validates() {
        let mut b = SpirvBuilder::new(EXEC_MODEL_GL_COMPUTE, "main");
        b.add_execution_mode(EXEC_MODE_LOCAL_SIZE, &[32, 1, 1]);
        let entry = b.alloc_id();
        b.enter_entry_block(entry);
        let (u32_ty, f32_ty) = (b.ty_u32(), b.ty_f32());
        let vec3 = b.ty_vec3_f32();
        let console_va = b.const_u64(0xf_1620_9200);
        let (found, tlas) = tlas_for(&mut b, 0x7fff_0000_0000, console_va);
        let (hit, done) = (b.alloc_id(), b.alloc_id());
        b.selection_merge(done);
        b.branch_cond(found, hit, done);
        b.label(hit);
        let query_ty = b.ty_ray_query();
        let query = b.local_var(query_ty);
        let (zero, one) = (b.const_f32(0.0), b.const_f32(1.0));
        let origin = b.composite_construct(vec3, &[zero, zero, zero]);
        let dir = b.composite_construct(vec3, &[zero, zero, one]);
        let (flags, mask) = (b.const_u32(0), b.const_u32(0xff));
        let tmax = b.const_f32(4096.0);
        b.emit(OP_RAY_QUERY_INITIALIZE_KHR, &[query, tlas, flags, mask, origin, zero, dir, tmax]);
        let bool_ty = b.ty_bool();
        let _ = b.emit_res(OP_RAY_QUERY_PROCEED_KHR, bool_ty, &[query]);
        let committed = b.const_u32(RAY_QUERY_COMMITTED);
        let _ = b.emit_res(OP_RAY_QUERY_GET_INTERSECTION_TYPE_KHR, u32_ty, &[query, committed]);
        let _ = b.emit_res(OP_RAY_QUERY_GET_INTERSECTION_INSTANCE_SBT_OFFSET_KHR, u32_ty, &[query, committed]);
        let _ = b.emit_res(OP_RAY_QUERY_GET_INTERSECTION_GEOMETRY_INDEX_KHR, u32_ty, &[query, committed]);
        let _ = b.emit_res(OP_RAY_QUERY_GET_INTERSECTION_T_KHR, f32_ty, &[query, committed]);
        b.branch(done);
        b.label(done);
        b.ret();
        let words = b.finish(entry);
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let Ok(mut child) = Command::new("spirv-val")
            .args(["--target-env", "vulkan1.3", "-"])
            .stdin(Stdio::piped())
            .stderr(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
        else {
            return;
        };
        child.stdin.take().unwrap().write_all(&bytes).unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "spirv-val: {}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    }
}
