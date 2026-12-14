use super::*;

struct Synthetic(Vec<u8>);

impl Synthetic {
    fn of(hooks: &Hooks) -> Self {
        let mut image = vec![
            0u8;
            hooks
                .checks()
                .iter()
                .map(|c| c.rva + c.expect.len())
                .max()
                .unwrap()
        ];
        for c in hooks.checks() {
            image[c.rva..c.rva + c.expect.len()].copy_from_slice(c.expect);
        }
        Self(image)
    }
}

impl Image for Synthetic {
    fn bytes_at(&self, rva: usize, len: usize) -> Option<&[u8]> {
        self.0.get(rva..rva.checked_add(len)?)
    }
}

fn retail() -> &'static Hooks {
    hooks(crate::RETAIL_BLAKE3).expect("a table for the retail build")
}

#[test]
fn the_table_is_for_the_retail_build_only() {
    assert!(hooks(&crate::RETAIL_BLAKE3.to_uppercase()).is_some());
    let image = Synthetic::of(retail());
    let other = "0".repeat(64);
    assert_eq!(
        for_build(&other, &image).unwrap_err(),
        HookError::UnknownBuild { blake3: other }
    );
    assert!(for_build(crate::RETAIL_BLAKE3, &image).is_ok());
}

#[test]
fn one_wrong_byte_refuses_and_names_the_entry() {
    let hooks = retail();
    let mut image = Synthetic::of(hooks);
    let broken = hooks.stream_pager.unwrap().alloc_map;
    image.0[broken.rva + 2] ^= 0xFF;
    let HookError::Mismatch(all) = hooks.verify(&image).unwrap_err() else {
        panic!("a mismatch")
    };
    assert_eq!(all.len(), 1);
    assert_eq!(
        (all[0].group, all[0].entry.as_str(), all[0].rva),
        ("stream_pager", "alloc_map", broken.rva)
    );
    assert_eq!(all[0].expected, broken.entry);
    assert!(all[0].to_string().starts_with("stream_pager.alloc_map at "));
}

#[test]
fn bytes_the_image_does_not_have_are_a_mismatch() {
    let hooks = retail();
    let image = Synthetic(Vec::new());
    let HookError::Mismatch(all) = hooks.verify(&image).unwrap_err() else {
        panic!("a mismatch")
    };
    assert_eq!(all.len(), hooks.checks().len());
    assert!(all.iter().all(|m| m.found.is_none()));
}

#[test]
fn a_call_site_that_differs_is_named() {
    let hooks = retail();
    let mut image = Synthetic::of(hooks);
    let site = hooks.mips.unwrap().ramp_layout;
    image.0[site.rva + 4] ^= 0x01;
    let HookError::Mismatch(all) = hooks.verify(&image).unwrap_err() else {
        panic!("a mismatch")
    };
    assert_eq!(all.len(), 1);
    assert_eq!(
        (all[0].group, all[0].entry.as_str(), all[0].rva),
        ("mips", "ramp_layout", site.rva)
    );
    assert_eq!(all[0].expected, site.bytes);
}
