use std::collections::HashMap;

use gimli::{EndianSlice, LittleEndian};
use object::{Object, ObjectSection};

type Slice<'a> = EndianSlice<'a, LittleEndian>;

fn short(path: &str) -> &str {
    path.split_once("crates/").or_else(|| path.split_once("apps/")).map_or(path, |(_, rest)| rest)
}

pub fn lines(data: &[u8], wanted: &[u64]) -> HashMap<u64, String> {
    let mut found = HashMap::new();
    let mut wanted: Vec<u64> = wanted.to_vec();
    wanted.sort_unstable();
    wanted.dedup();
    let Ok(file) = object::File::parse(data) else {
        return found;
    };
    let load = |id: gimli::SectionId| -> Result<Slice<'_>, gimli::Error> {
        let bytes = file.section_by_name(id.name()).and_then(|section| section.data().ok()).unwrap_or(&[]);
        Ok(EndianSlice::new(bytes, LittleEndian))
    };
    let Ok(dwarf) = gimli::Dwarf::load(load) else {
        return found;
    };
    let mut units = dwarf.units();
    while let Ok(Some(header)) = units.next() {
        let Ok(unit) = dwarf.unit(header) else {
            continue;
        };
        let Some(program) = unit.line_program.clone() else {
            continue;
        };
        let mut rows = program.rows();
        let mut before: Option<(u64, u64, u64)> = None;
        let mut hits: Vec<(u64, u64, u64)> = Vec::new();
        while let Ok(Some((_, row))) = rows.next_row() {
            let at = row.address();
            if let Some((from, file, line)) = before
                && from < at
            {
                let first = wanted.partition_point(|&address| address < from);
                for &address in wanted[first..].iter().take_while(|&&address| address < at) {
                    hits.push((address, file, line));
                }
            }
            before = if row.end_sequence() { None } else { Some((at, row.file_index(), row.line().map_or(0, std::num::NonZeroU64::get))) };
        }
        if hits.is_empty() {
            continue;
        }
        let header = rows.header();
        let text = |value: gimli::AttributeValue<Slice<'_>>| dwarf.attr_string(&unit, value).ok().map(|text| text.to_string_lossy().into_owned());
        for (address, file, line) in hits {
            let Some(entry) = header.file(file) else {
                continue;
            };
            let name = text(entry.path_name()).unwrap_or_default();
            let folder = entry.directory(header).and_then(text).unwrap_or_default();
            let path = if name.starts_with('/') || folder.is_empty() { name } else { format!("{folder}/{name}") };
            found.insert(address, format!("{}:{line}", short(&path)));
        }
    }
    found
}
