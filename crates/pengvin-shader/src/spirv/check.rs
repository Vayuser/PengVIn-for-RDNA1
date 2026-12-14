use super::lower::LoweringCtx;
use super::ops::*;

impl LoweringCtx<'_> {
    fn descriptor_base(&mut self, w0: u32, w1: u32) -> u32 {
        let u32_ty = self.b.ty_u32();
        let u64_ty = self.b.ty_u64();
        let byte = self.b.const_u32(0xff);
        let high = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[w1, byte]);
        let base = self.pack_u64(w0, high);
        let eight = self.b.const_u64(8);
        self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u64_ty, &[base, eight])
    }

    pub(crate) fn node_address(&mut self, desc: [u32; 4], node: u32) -> u32 {
        let u64_ty = self.b.ty_u64();
        let base = self.descriptor_base(desc[0], desc[1]);
        let index = self.b.const_u64(!7);
        let index = self.b.emit_res(OP_BITWISE_AND, u64_ty, &[node, index]);
        let three = self.b.const_u64(3);
        let offset = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u64_ty, &[index, three]);
        self.b.emit_res(OP_I_ADD, u64_ty, &[base, offset])
    }
}
