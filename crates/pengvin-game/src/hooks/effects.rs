use super::{CallSite, Check, Checks};

#[derive(Debug, Clone, Copy)]
pub struct Vignette {
    pub build_call: CallSite,
    pub values: usize,
    pub intensity: usize,
    pub gradient_colours: [usize; 2],
    pub gradient_factors: [usize; 2],
    pub requested: [usize; 2],
}

impl Checks for Vignette {
    fn checks(&self, group: &'static str, out: &mut Vec<Check>) {
        self.build_call.push(group, "build_call", out);
    }
}

#[derive(Debug, Clone, Copy)]
pub struct DepthOfField {
    pub mode_store: usize,
    pub mode_store_code: &'static [u8; 6],
}

impl Checks for DepthOfField {
    fn checks(&self, group: &'static str, out: &mut Vec<Check>) {
        out.push(Check {
            group,
            entry: "mode_store".to_owned(),
            rva: self.mode_store,
            expect: self.mode_store_code,
        });
    }
}
