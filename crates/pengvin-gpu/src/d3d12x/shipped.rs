use std::{fs, io, path::Path};

pub(crate) const MAGIC: &[u8; 4] = b"PS\0\x09";
const HEADER: usize = 0x80;
const GRAPHICS_ENTRY: usize = 0x70;
const COMPUTE_ENTRY: usize = 0x18;
const STAGE_PAIRS: usize = 7;
const FIRST_ALIGN: usize = 4096;
const NEXT_ALIGN: usize = 16;
const CHUNK: usize = 64 << 10;
const ABSENT: u32 = u32::MAX;
const CONTAINER: [u8; 4] = [0xe7, 0xdc, 0x0d, 0x00];
const SOURCE_HASH: usize = 28;

pub(crate) struct Shipped {
    data: Vec<u8>,
    graphics: usize,
    compute: usize,
    data_table: usize,
    code_table: usize,
    data_section: usize,
    code_section: usize,
    blobs: usize,
    codes: usize,
}

pub(crate) struct Graphics<'a> {
    pub header: &'a [u8],
    pub targets: &'a [u8],
    pub pixel: Option<(&'a [u8], &'a [u8])>,
    pub vertex: Option<(&'a [u8], &'a [u8])>,
    pub primitive: Option<(&'a [u8], &'a [u8])>,
    pub other_stages: bool,
}

pub(crate) struct Compute<'a> {
    pub packet: &'a [u8],
    pub hash: &'a [u8],
    pub code: &'a [u8],
    pub meta: &'a [u8],
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}

impl Shipped {
    pub(crate) fn open(game: &Path) -> Result<Self, String> {
        let path = game.join("shaders.rpf");
        let archive = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let start = find(&archive).ok_or_else(|| format!("{}: no pipeline database", path.display()))?;
        let data = inflate(&archive, start)?;
        drop(archive);
        Self::parse(data)
    }

    fn parse(data: Vec<u8>) -> Result<Self, String> {
        if data.len() < HEADER || &data[..4] != MAGIC {
            return Err("pipeline database: unknown header".into());
        }
        let n = |at: usize| u32_at(&data, at) as usize;
        let (graphics, compute, blobs, codes, data_size, code_size) =
            (n(0x50), n(0x54), n(0x58), n(0x5c), n(0x60), n(0x64));
        let data_table = HEADER + graphics * GRAPHICS_ENTRY + compute * COMPUTE_ENTRY;
        let code_table = data_table + 8 * blobs;
        let data_section = code_table + 8 * codes;
        let code_section = data_section + data_size;
        if code_section + code_size != data.len() {
            return Err(format!(
                "pipeline database: its tables end at {:#x}, the data at {:#x}",
                code_section + code_size,
                data.len()
            ));
        }
        let db = Self {
            data,
            graphics,
            compute,
            data_table,
            code_table,
            data_section,
            code_section,
            blobs,
            codes,
        };
        for k in 0..blobs {
            db.blob(k as u32)?;
        }
        for k in 0..codes {
            db.code(k as u32)?;
        }
        Ok(db)
    }

    pub(crate) fn graphics_count(&self) -> usize {
        self.graphics
    }

    pub(crate) fn compute_count(&self) -> usize {
        self.compute
    }

    fn table(&self, table: usize, section: usize, end: usize, count: usize, k: u32) -> Result<&[u8], String> {
        let k = k as usize;
        if k >= count {
            return Err(format!("pipeline database: blob {k} of {count}"));
        }
        let at = table + 8 * k;
        let (offset, size) = (u32_at(&self.data, at) as usize, u32_at(&self.data, at + 4) as usize);
        let (from, to) = (section + offset, section + offset + size);
        if to > end {
            return Err(format!("pipeline database: blob {k} past its section"));
        }
        Ok(&self.data[from..to])
    }

    fn blob(&self, k: u32) -> Result<&[u8], String> {
        self.table(self.data_table, self.data_section, self.code_section, self.blobs, k)
    }

    fn code(&self, k: u32) -> Result<&[u8], String> {
        self.table(self.code_table, self.code_section, self.data.len(), self.codes, k)
    }

    pub(crate) fn graphics(&self, k: usize) -> Result<Graphics<'_>, String> {
        if k >= self.graphics {
            return Err(format!("pipeline database: graphics entry {k} of {}", self.graphics));
        }
        let e = &self.data[HEADER + GRAPHICS_ENTRY * k..HEADER + GRAPHICS_ENTRY * (k + 1)];
        let pair = |j: usize| -> Result<Option<(&[u8], &[u8])>, String> {
            let (code, blob) = (u32_at(e, 0x38 + 8 * j), u32_at(e, 0x3c + 8 * j));
            match (code, blob) {
                (ABSENT, ABSENT) => Ok(None),
                (ABSENT, _) | (_, ABSENT) => Err(format!("pipeline database: graphics entry {k} has half a stage")),
                _ => Ok(Some((self.code(code)?, self.blob(blob)?))),
            }
        };
        let mut other_stages = false;
        for j in 3..STAGE_PAIRS {
            other_stages |= pair(j)?.is_some();
        }
        Ok(Graphics {
            header: self.blob(u32_at(e, 8))?,
            targets: self.blob(u32_at(e, 12))?,
            pixel: pair(0)?,
            vertex: pair(1)?,
            primitive: pair(2)?,
            other_stages,
        })
    }

    pub(crate) fn graphics_stage_metas(&self, k: usize) -> Result<Vec<&[u8]>, String> {
        if k >= self.graphics {
            return Err(format!("pipeline database: graphics entry {k} of {}", self.graphics));
        }
        let e = &self.data[HEADER + GRAPHICS_ENTRY * k..HEADER + GRAPHICS_ENTRY * (k + 1)];
        let mut metas = Vec::new();
        for j in 0..STAGE_PAIRS {
            match (u32_at(e, 0x38 + 8 * j), u32_at(e, 0x3c + 8 * j)) {
                (ABSENT, ABSENT) => {}
                (ABSENT, _) | (_, ABSENT) => return Err(format!("pipeline database: graphics entry {k} has half a stage")),
                (_, blob) => metas.push(self.blob(blob)?),
            }
        }
        Ok(metas)
    }

    pub(crate) fn graphics_render_state_header(&self, k: usize) -> Result<(&[u8], bool), String> {
        if k >= self.graphics {
            return Err(format!("pipeline database: graphics entry {k} of {}", self.graphics));
        }
        let e = &self.data[HEADER + GRAPHICS_ENTRY * k..HEADER + GRAPHICS_ENTRY * (k + 1)];
        let (code, blob) = (u32_at(e, 0x38 + 8 * 2), u32_at(e, 0x3c + 8 * 2));
        let primitive = match (code, blob) {
            (ABSENT, ABSENT) => false,
            (ABSENT, _) | (_, ABSENT) => {
                return Err(format!("pipeline database: graphics entry {k} has half a primitive stage"));
            }
            _ => true,
        };
        Ok((self.blob(u32_at(e, 8))?, primitive))
    }

    pub(crate) fn compute(&self, k: usize) -> Result<Compute<'_>, String> {
        if k >= self.compute {
            return Err(format!("pipeline database: compute entry {k} of {}", self.compute));
        }
        let at = HEADER + GRAPHICS_ENTRY * self.graphics + COMPUTE_ENTRY * k;
        let e = &self.data[at..at + COMPUTE_ENTRY];
        Ok(Compute {
            packet: self.blob(u32_at(e, 8))?,
            hash: self.blob(u32_at(e, 12))?,
            code: self.code(u32_at(e, 16))?,
            meta: self.blob(u32_at(e, 20))?,
        })
    }
}

type Piece<'a> = Option<(&'a [u8], &'a [u8])>;

fn feed(h: &mut blake3::Hasher, bytes: &[u8]) {
    h.update(&(bytes.len() as u64).to_le_bytes());
    h.update(bytes);
}

pub(crate) fn graphics_source(header: &[u8], targets: &[u8], pixel: Piece, vertex: Piece, primitive: Piece) -> [u8; 32] {
    let mut h = blake3::Hasher::new();
    h.update(b"graphics");
    feed(&mut h, header);
    feed(&mut h, targets);
    for piece in [pixel, vertex, primitive] {
        match piece {
            Some((code, data)) => {
                h.update(&[1]);
                feed(&mut h, code);
                feed(&mut h, data);
            }
            None => {
                h.update(&[0]);
            }
        }
    }
    *h.finalize().as_bytes()
}

pub(crate) fn compute_source(packet: &[u8], hash: &[u8], code: &[u8], meta: &[u8]) -> [u8; 32] {
    let mut h = blake3::Hasher::new();
    h.update(b"compute");
    for piece in [packet, hash, code, meta] {
        feed(&mut h, piece);
    }
    *h.finalize().as_bytes()
}

pub(crate) fn source_hash(meta: &[u8]) -> Option<[u8; 16]> {
    let at = meta.len().checked_sub(SOURCE_HASH)?;
    meta[at..at + 16].try_into().ok()
}

fn container_name(archive: &[u8], tag: usize) -> Option<&str> {
    let end = tag.checked_sub(1)?;
    if archive[end] != 0 {
        return None;
    }
    let named = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b':';
    let mut found = None;
    let mut start = end;
    while start > 1 && tag - start < 255 && named(archive[start - 1]) {
        start -= 1;
        if usize::from(archive[start - 1]) == tag - start {
            found = Some(start);
        }
    }
    let name = std::str::from_utf8(&archive[found?..end]).ok()?;
    Some(name.rsplit(':').next().unwrap_or(name))
}

pub(crate) fn visit_named_containers(
    game: &Path,
    prefix: &str,
    visit: impl FnMut(&str, Result<pengvin_shader::Container<'_>, String>),
) -> Result<(), String> {
    visit_containers(game, prefix, None, visit)
}

/// The named containers of `shaders.rpf` whose name holds one of `wants`; the others are not unpacked.
pub(crate) fn visit_named_containers_matching(
    game: &Path,
    wants: &[&str],
    visit: impl FnMut(&str, Result<pengvin_shader::Container<'_>, String>),
) -> Result<(), String> {
    visit_containers(game, "", Some(wants), visit)
}

fn visit_containers(
    game: &Path,
    prefix: &str,
    wants: Option<&[&str]>,
    visit: impl FnMut(&str, Result<pengvin_shader::Container<'_>, String>),
) -> Result<(), String> {
    visit_containers_as_bytes(game, prefix, wants, &mut |_, _| (), visit)
}

/// As [`visit_containers`], and to `raw` every container's bytes too, as the title reads them.
pub(crate) fn visit_containers_as_bytes(
    game: &Path,
    prefix: &str,
    wants: Option<&[&str]>,
    raw: &mut dyn FnMut(&str, &[u8]),
    mut visit: impl FnMut(&str, Result<pengvin_shader::Container<'_>, String>),
) -> Result<(), String> {
    visit_named_container_bytes(game, prefix, wants, |name, bytes| {
        visit(name, bytes.and_then(|out| pengvin_shader::Container::parse(out).map_err(|why| why.to_string())));
    })
}

fn visit_named_container_bytes(
    game: &Path,
    prefix: &str,
    wants: Option<&[&str]>,
    mut visit: impl FnMut(&str, Result<&[u8], String>),
) -> Result<(), String> {
    let path = game.join("shaders.rpf");
    let archive = fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut from = 5;
    while let Some(k) = archive.get(from..).and_then(|rest| rest.windows(4).position(|w| w == CONTAINER)) {
        let at = from + k;
        from = at + 4;
        if at + 12 > archive.len() {
            break;
        }
        let (stored, inflated) = (u32_at(&archive, at - 4) as usize, u32_at(&archive, at + 8) as usize);
        if stored == 0 || stored != u32_at(&archive, at + 4) as usize || inflated > 16 << 20 {
            continue;
        }
        let (Some(name), Some(input)) = (container_name(&archive, at - 5), archive.get(at + 12..at + 12 + stored)) else {
            continue;
        };
        let named = name.starts_with(prefix);
        let wanted = named && wants.is_none_or(|wants| wants.iter().any(|want| name.contains(want)));
        if !wanted {
            continue;
        }
        let mut out = vec![0u8; inflated];
        let mut z = zlib_rs::Inflate::new(false, 15);
        if z.decompress(input, &mut out, zlib_rs::InflateFlush::NoFlush).is_err() || z.total_out() as usize != inflated {
            visit(name, Err("container did not decompress to its declared size".into()));
            continue;
        }
        raw(name, &out);
        visit(name, pengvin_shader::Container::parse(&out).map_err(|why| why.to_string()));
    }
    Ok(())
}

/// Writes the inflated DXBC container of each requested `--compute K` and each stage of each
/// `--graphics K` into `out`, matched by the container's `HASH` part. Returns `(label, written_path)`
/// for every requested stage, with `None` when no matching container was found in `shaders.rpf`.
pub(crate) fn export_containers(
    game: &Path,
    out: &Path,
    compute: &[usize],
    graphics: &[usize],
) -> Result<Vec<(String, Option<String>)>, String> {
    use std::collections::HashMap;

    fs::create_dir_all(out).map_err(|e| format!("{}: {e}", out.display()))?;
    let db = Shipped::open(game)?;
    let mut wanted: Vec<(String, [u8; 16])> = Vec::new();
    for &k in compute {
        if k >= db.compute_count() {
            return Err(format!(
                "compute {k}: out of range (shaders.rpf has {} compute entries)",
                db.compute_count()
            ));
        }
        let c = db.compute(k)?;
        let hash = source_hash(c.meta).ok_or_else(|| format!("compute {k}: no source hash in metadata"))?;
        wanted.push((format!("compute-{k}"), hash));
    }
    for &k in graphics {
        if k >= db.graphics_count() {
            return Err(format!(
                "graphics {k}: out of range (shaders.rpf has {} graphics entries)",
                db.graphics_count()
            ));
        }
        let g = db.graphics(k)?;
        if g.other_stages {
            eprintln!("graphics {k}: note: hull/domain/geometry stages present and not exported");
        }
        for (stage, piece) in [
            ("pixel", g.pixel),
            ("vertex", g.vertex_stage()),
            ("primitive", g.primitive),
        ] {
            if let Some((_, meta)) = piece {
                let hash = source_hash(meta)
                    .ok_or_else(|| format!("graphics {k} {stage}: no source hash in metadata"))?;
                wanted.push((format!("graphics-{k}-{stage}"), hash));
            }
        }
    }
    let mut by_hash: HashMap<[u8; 16], Vec<usize>> = HashMap::new();
    for (idx, (_, hash)) in wanted.iter().enumerate() {
        by_hash.entry(*hash).or_default().push(idx);
    }
    let mut found: Vec<Option<String>> = vec![None; wanted.len()];
    let mut write_err: Option<String> = None;
    visit_named_container_bytes(game, "", None, |name, bytes| {
        if write_err.is_some() {
            return;
        }
        let Ok(bytes) = bytes else { return };
        let Ok(container) = pengvin_shader::Container::parse(bytes) else { return };
        let Some(hash) = container
            .part(pengvin_shader::FourCC(*b"HASH"))
            .and_then(|part| part.data.get(4..20))
            .and_then(|s| <[u8; 16]>::try_from(s).ok())
        else {
            return;
        };
        let Some(slots) = by_hash.get(&hash) else { return };
        for &slot in slots {
            if found[slot].is_some() {
                continue;
            }
            let file = format!("{}-{name}.dxbc", wanted[slot].0);
            let path = out.join(&file);
            match fs::write(&path, bytes) {
                Ok(()) => found[slot] = Some(file),
                Err(e) => {
                    write_err = Some(format!("{}: {e}", path.display()));
                    return;
                }
            }
        }
    })?;
    if let Some(err) = write_err {
        return Err(err);
    }
    Ok(wanted.into_iter().zip(found).map(|((label, _), file)| (label, file)).collect())
}

pub(crate) fn program_names(game: &Path) -> Result<Vec<(u64, String)>, String> {
    let mut names = Vec::new();
    visit_named_containers(game, "", |name, container| {
        let hash = container.ok().and_then(|c| c.part(pengvin_shader::FourCC(*b"HASH")).and_then(|part| part.data.get(4..12)).map(<[u8]>::to_vec));
        if let Some(hash) = hash.and_then(|hash| <[u8; 8]>::try_from(hash).ok()) {
            names.push((u64::from_le_bytes(hash), name.to_owned()));
        }
    })?;
    Ok(names)
}

pub(crate) fn embedded_hashes(file: &Path) -> Vec<[u8; 16]> {
    let Ok(bytes) = fs::read(file) else { return Vec::new() };
    let mut found = Vec::new();
    visit_embedded(&bytes, |c, _| {
        if let Some(hash) = c.part(pengvin_shader::FourCC(*b"HASH")).and_then(|p| p.data.get(4..20)) {
            found.extend(<[u8; 16]>::try_from(hash));
        }
    });
    found
}

pub(crate) fn visit_embedded(bytes: &[u8], mut visit: impl FnMut(&pengvin_shader::Container<'_>, &[u8])) {
    let mut from = 0;
    while let Some(k) = bytes.get(from..).and_then(|rest| rest.windows(4).position(|w| w == b"DXBC")) {
        let at = from + k;
        from = at + 4;
        let Ok(c) = pengvin_shader::Container::parse(&bytes[at..]) else { continue };
        let size = u32_at(bytes, at + 24) as usize;
        visit(&c, &bytes[at..at + size]);
    }
}

impl Graphics<'_> {
    fn vertex_stage(&self) -> Option<(&[u8], &[u8])> {
        if self.primitive.is_some() { None } else { self.vertex }
    }

    pub(crate) fn source(&self) -> [u8; 32] {
        graphics_source(self.header, self.targets, self.pixel, self.vertex_stage(), self.primitive)
    }
}

impl Compute<'_> {
    pub(crate) fn source(&self) -> [u8; 32] {
        compute_source(self.packet, self.hash, self.code, self.meta)
    }
}

fn zlib_header(b: &[u8]) -> bool {
    b.len() >= 2 && b[0] == 0x78 && b[1] & 0x20 == 0 && (u16::from(b[0]) << 8 | u16::from(b[1])) % 31 == 0
}

fn find(archive: &[u8]) -> Option<usize> {
    (0..archive.len().saturating_sub(2))
        .step_by(FIRST_ALIGN)
        .filter(|&at| zlib_header(&archive[at..]))
        .find(|&at| {
            let mut head = [0u8; 4];
            stream(&archive[at..], &mut head).is_some_and(|(_, out)| out == head.len()) && &head == MAGIC
        })
}

fn stream(input: &[u8], out: &mut [u8]) -> Option<(usize, usize)> {
    let mut z = zlib_rs::Inflate::new(true, 15);
    let status = z.decompress(input, out, zlib_rs::InflateFlush::NoFlush).ok()?;
    let done = status == zlib_rs::Status::StreamEnd;
    (done || z.total_out() as usize == out.len()).then(|| (z.total_in() as usize, z.total_out() as usize))
}

fn inflate(archive: &[u8], start: usize) -> Result<Vec<u8>, String> {
    let mut head = vec![0u8; HEADER];
    stream(&archive[start..], &mut head).ok_or("pipeline database: its first stream does not inflate")?;
    let n = |at: usize| u32_at(&head, at) as usize;
    let total = HEADER
        + n(0x50) * GRAPHICS_ENTRY
        + n(0x54) * COMPUTE_ENTRY
        + 8 * (n(0x58) + n(0x5c))
        + n(0x60)
        + n(0x64);
    let mut data = vec![0u8; total];
    let mut at = start;
    let mut done = 0;
    while done < total {
        let want = CHUNK.min(total - done);
        let input = archive.get(at..).unwrap_or(&[]);
        let mut z = zlib_rs::Inflate::new(true, 15);
        let mut status = z
            .decompress(input, &mut data[done..done + want], zlib_rs::InflateFlush::NoFlush)
            .map_err(|e| format!("pipeline database: stream at {at:#x}: {e:?}"))?;
        if status != zlib_rs::Status::StreamEnd && z.total_out() as usize == want {
            let used = z.total_in() as usize;
            status = z
                .decompress(&input[used..], &mut [0u8; 1], zlib_rs::InflateFlush::NoFlush)
                .map_err(|e| format!("pipeline database: stream at {at:#x}: {e:?}"))?;
        }
        if status != zlib_rs::Status::StreamEnd || z.total_out() as usize != want {
            return Err(format!("pipeline database: stream at {at:#x} gives {} of {want} bytes", z.total_out()));
        }
        done += want;
        at = (at + z.total_in() as usize).next_multiple_of(NEXT_ALIGN);
    }
    Ok(data)
}

pub(crate) fn export(game: &Path, out: &Path) -> Result<(usize, usize, usize), String> {
    let db = Shipped::open(game)?;
    fs::create_dir_all(out).map_err(|e| format!("{}: {e}", out.display()))?;
    let (mut graphics, mut compute, mut other) = (0, 0, 0);
    for k in 0..db.graphics_count() {
        let Ok(g) = db.graphics(k) else {
            other += 1;
            continue;
        };
        if g.other_stages {
            other += 1;
            continue;
        }
        let dir = out.join(format!("1c8_{k:016x}"));
        write_graphics(&dir, &g).map_err(|e| format!("{}: {e}", dir.display()))?;
        graphics += 1;
    }
    for k in 0..db.compute_count() {
        let Ok(c) = db.compute(k) else {
            other += 1;
            continue;
        };
        let dir = out.join(format!("218_{k:016x}"));
        write_pieces(&dir, &[(1, c.packet), (3, c.hash), (5, c.code), (7, c.meta)])
            .map_err(|e| format!("{}: {e}", dir.display()))?;
        compute += 1;
    }
    Ok((graphics, compute, other))
}

fn write_graphics(dir: &Path, g: &Graphics<'_>) -> io::Result<()> {
    let mut files = vec![(1, g.header), (3, g.targets)];
    for (i, piece) in [(5, g.pixel), (9, g.vertex_stage()), (13, g.primitive)] {
        if let Some((code, meta)) = piece {
            files.push((i, code));
            files.push((i + 2, meta));
        }
    }
    write_pieces(dir, &files)
}

fn write_pieces(dir: &Path, files: &[(usize, &[u8])]) -> io::Result<()> {
    match fs::create_dir(dir) {
        Ok(()) => (),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists && fs::symlink_metadata(dir)?.is_dir() => {
            for entry in fs::read_dir(dir)? {
                let entry = entry?;
                let name = entry.file_name();
                let piece = name.to_str().and_then(|name| name.strip_prefix('w')?.strip_suffix(".bin")?.split_once('_'));
                if piece.is_some_and(|(word, size)| word.parse::<usize>().is_ok() && usize::from_str_radix(size, 16).is_ok()) {
                    fs::remove_file(entry.path())?;
                }
            }
        }
        Err(e) => return Err(e),
    }
    for (i, data) in files {
        fs::write(dir.join(format!("w{i}_{:x}.bin", data.len())), data)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_index_past_its_table_is_an_error_not_a_read_of_the_next_one() {
        // One graphics entry and no compute ones: compute 0 would start where the table ends, graphics 1 likewise.
        let mut data = vec![0u8; HEADER + GRAPHICS_ENTRY];
        data[..4].copy_from_slice(MAGIC);
        data[0x50..0x54].copy_from_slice(&1u32.to_le_bytes());
        let db = Shipped::parse(data).unwrap();
        assert!(db.graphics(1).is_err() && db.compute(0).is_err());
        assert!(db.graphics(usize::MAX).is_err() && db.compute(usize::MAX).is_err());
    }

    #[test]
    #[ignore = "reads the title's shaders.rpf from config.toml's game"]
    fn the_shipped_ray_programs_lower_and_validate_in_both_wave_modes() {
        use pengvin_probe::Mutex;
        use pengvin_shader::spirv::{RayNodes, ShaderOptions, SpirvError, Target, Wave64, translate_gfx10_to_spirv};
        const REFUSAL: &str = "ray queries under Wave64::Paired with coop_barrier are not supported yet";
        const ARMS: [(&str, Wave64, bool); 2] = [("native", Wave64::Native, false), ("paired+nvidia", Wave64::Paired, true)];
        #[derive(Clone, Copy, PartialEq)]
        enum Answer {
            Valid,
            Invalid,
            Refused,
            Other,
        }
        let game = pengvin_core::paths::configured("game").expect("game in config.toml");
        let db = Shipped::open(Path::new(&game)).unwrap();
        let walks = Target::default();
        let mut seen = std::collections::HashSet::new();
        let mut programs = Vec::new();
        for k in 0..db.compute_count() {
            let c = db.compute(k).unwrap();
            let p = pengvin_shader::fspx_compute_slices(c.packet, c.hash, c.code, c.meta, None).unwrap();
            let Some(census) = pengvin_shader::spirv::rt_census(&p.code, p.wave64, &walks).unwrap() else {
                continue;
            };
            if seen.insert((census.id, census.wave64)) {
                programs.push((census.id, p));
            }
        }
        assert!(!programs.is_empty(), "no shipped compute program has a BVH intersect");
        let answer = |p: &pengvin_shader::NativeProgram, mode, nvidia| {
            let mut opts = ShaderOptions::from_native(p);
            opts.target.ray_nodes = RayNodes::Structures;
            opts.target.wave64 = mode;
            opts.target.nvidia_shapes = nvidia;
            match translate_gfx10_to_spirv(&p.code, &opts) {
                Err(SpirvError::Lowering(why)) if why.contains(REFUSAL) => {
                    return (Answer::Refused, "refused: ray query under a non-uniform barrier".to_string());
                }
                Err(e) => return (Answer::Other, e.to_string()),
                Ok(_) => (),
            }
            opts.strip_custom_ext_for_validation = true;
            match translate_gfx10_to_spirv(&p.code, &opts).map_err(|e| e.to_string()).and_then(|c| spirv_val(&c.words)) {
                Ok(()) => (Answer::Valid, "lowered, valid".to_string()),
                Err(why) => (Answer::Invalid, format!("lowered, spirv-val: {}", why.lines().next().unwrap_or_default())),
            }
        };
        let next = Mutex::new(0usize);
        let answers = Mutex::new(vec![[(Answer::Other, String::new()), (Answer::Other, String::new())]; programs.len()]);
        std::thread::scope(|scope| {
            for _ in 0..std::thread::available_parallelism().map_or(1, usize::from) {
                scope.spawn(|| {
                    loop {
                        let k = {
                            let mut next = next.lock().unwrap();
                            *next += 1;
                            *next - 1
                        };
                        let Some((_, p)) = programs.get(k) else { break };
                        let both = ARMS.map(|(_, mode, nvidia)| answer(p, mode, nvidia));
                        answers.lock().unwrap()[k] = both;
                    }
                });
            }
        });
        let answers = answers.into_inner().unwrap();
        let mut rows = String::from("program\twave\tthreads\tarm\tanswer\n");
        for ((id, p), both) in programs.iter().zip(&answers) {
            let threads = ShaderOptions::from_native(p).workgroup_size;
            for ((name, ..), (_, text)) in ARMS.iter().zip(both) {
                rows += &format!("{id:08x}\t{}\t{threads:?}\t{name}\t{text}\n", if p.wave64 { 64 } else { 32 });
            }
        }
        let out = std::env::temp_dir().join("pengvin-rt-census");
        fs::create_dir_all(&out).unwrap();
        let file = out.join("paired.tsv");
        fs::write(&file, rows).unwrap();
        let wave64 = programs.iter().filter(|(_, p)| p.wave64).count();
        println!("shipped programs with a ray walk: {} ({wave64} in 64-lane waves)", programs.len());
        let mut wrong = 0;
        for (arm, (name, ..)) in ARMS.iter().enumerate() {
            let count = |what| answers.iter().filter(|both| both[arm].0 == what).count();
            let (valid, invalid, refused, other) =
                (count(Answer::Valid), count(Answer::Invalid), count(Answer::Refused), count(Answer::Other));
            println!(
                "{name}: {valid} lowered and valid, {invalid} lowered and rejected by spirv-val, \
                 {refused} refused for a ray query under a non-uniform barrier, {other} other"
            );
            wrong += invalid + refused + other;
        }
        println!("rows: {}", file.display());
        assert_eq!(wrong, 0, "shipped ray programs that do not lower to valid SPIR-V; the rows say which and why");
    }

    /// Diagnostic: every shipped compute program with a BVH intersect, as a TSV, and which of them
    /// the runs whose logs are named in `PENGVIN_LOGS` (path separated by `:`) compiled.
    #[test]
    #[ignore = "reads the title's shaders.rpf from config.toml's game"]
    fn rt_program_list() {
        use pengvin_probe::Mutex;
        use pengvin_shader::spirv::{
            RayNodes, ShaderOptions, program_id, ray_diag_site_block, rayquery_walks, translate_gfx10_to_spirv,
        };
        // A walking site: its program's id, the program's name, 64-lane waves, the site's offset in
        // the code, bvh64, the block it counts in, and where the program was read from.
        type Site = (u32, String, bool, u32, bool, u64, &'static str);
        let game = pengvin_core::paths::configured("game").expect("game in config.toml");
        let names = std::cell::RefCell::new(std::collections::HashMap::<[u8; 16], String>::new());
        let sites = std::cell::RefCell::new(Vec::<Site>::new());
        let seen = std::cell::RefCell::new(std::collections::HashSet::new());
        let add = |id: u32, name: String, wave64: bool, code: &[u8], from: &'static str| {
            let Ok(walks) = rayquery_walks(code, wave64) else {
                return;
            };
            for w in &walks {
                if seen.borrow_mut().insert((id, w.at)) {
                    let block = ray_diag_site_block(id, w.at as u32);
                    sites.borrow_mut().push((id, name.clone(), wave64, w.at as u32, w.bvh64, block, from));
                }
            }
        };
        visit_named_containers(Path::new(&game), "", |name, container| {
            let Ok(c) = container else { return };
            if let Some(h) = c.part(pengvin_shader::FourCC(*b"HASH")).and_then(|p| p.data.get(4..20)) {
                names.borrow_mut().entry(h.try_into().unwrap()).or_insert_with(|| name.to_owned());
            }
            let Some(part) = pengvin_shader::selected_native_part(&c) else { return };
            if let Ok(programs) = pengvin_shader::native_programs(part.data) {
                for p in &programs {
                    if p.stage == pengvin_shader::HwStage::Cs {
                        add(program_id(&p.code), name.to_owned(), p.wave64, &p.code, "container");
                    }
                }
            }
        })
        .unwrap();
        let from_containers = sites.borrow().len();

        let db = Shipped::open(Path::new(&game)).unwrap();
        let mut programs = Vec::new();
        let mut listed = std::collections::HashSet::new();
        let (mut total, mut unsliced) = (0usize, 0usize);
        for k in 0..db.compute_count() {
            let c = db.compute(k).unwrap();
            total += 1;
            let name = source_hash(c.meta).and_then(|h| names.borrow().get(&h).cloned()).unwrap_or_default();
            // The title's root signature chooses the slice's root layout; the code is the same in each.
            let Some(p) = [None, Some(0x0100_0000u32), Some(0x400), Some(0x800), Some(0xc00)]
                .into_iter()
                .find_map(|f| pengvin_shader::fspx_compute_slices(c.packet, c.hash, c.code, c.meta, f).ok())
            else {
                unsliced += 1;
                continue;
            };
            let id = program_id(&p.code);
            add(id, name.clone(), p.wave64, &p.code, "database");
            if listed.insert(id) {
                programs.push((id, p, name));
            }
        }

        let mut sites = sites.into_inner();
        sites.sort();
        let mut rows = String::from("program\tname\twave\tsite\tbvh64\tblock\tfrom\n");
        for (id, name, wave64, site, bvh64, block, from) in &sites {
            rows += &format!("{id:08x}\t{name}\t{}\t{site:#x}\t{bvh64}\t{block}\t{from}\n", if *wave64 { 64 } else { 32 });
        }
        let out = std::env::temp_dir().join("pengvin-rt-sites.tsv");
        fs::write(&out, &rows).unwrap();
        let wave64 = programs.iter().filter(|(_, p, _)| p.wave64).count();
        println!("shipped compute programs: {total} ({unsliced} not sliced)");
        println!(
            "walking sites: {from_containers} from the containers' programs, {} in all; database programs with a walk: {} ({wave64} in 64-lane waves)",
            sites.len(),
            programs.len()
        );
        println!("rows: {} {}", out.display(), sites.len());

        let translate = std::env::var_os("PENGVIN_RT_TRANSLATE").is_some();
        if translate {
            // Every ray program, lowered for a card without bvh64, with the diagnostic counters on
            // and off: both must be SPIR-V the validator takes.
            let one = |p: &pengvin_shader::NativeProgram, diag: bool| -> Result<usize, String> {
                let mut opts = ShaderOptions::from_native(p);
                opts.target.ray_nodes = RayNodes::Lowered;
                opts.ray_diag_counter = diag.then(|| crate::d3d12x::ray_diag::packed(0x1234_5678));
                opts.strip_custom_ext_for_validation = true;
                let c = translate_gfx10_to_spirv(&p.code, &opts).map_err(|e| e.to_string())?;
                spirv_val(&c.words)?;
                Ok(c.words.len())
            };
            let next = Mutex::new(0usize);
            let answers = Mutex::new(vec![(String::new(), String::new()); programs.len()]);
            std::thread::scope(|scope| {
                for _ in 0..std::thread::available_parallelism().map_or(1, usize::from).min(24) {
                    scope.spawn(|| loop {
                        let k = {
                            let mut next = next.lock().unwrap();
                            *next += 1;
                            *next - 1
                        };
                        let Some((_, p, _)) = programs.get(k) else { break };
                        let plain = one(p, false).map(|w| format!("ok {w}")).unwrap_or_else(|e| format!("ERR {}", e.lines().next().unwrap_or_default()));
                        let diag = one(p, true).map(|w| format!("ok {w}")).unwrap_or_else(|e| format!("ERR {}", e.lines().next().unwrap_or_default()));
                        answers.lock().unwrap()[k] = (plain, diag);
                    });
                }
            });
            let mut tsv = String::from("program\tplain\tdiag\n");
            let answers = answers.into_inner().unwrap();
            for ((id, _, _), (plain, diag)) in programs.iter().zip(&*answers) {
                tsv += &format!("{id:08x}\t{plain}\t{diag}\n");
            }
            let tsv_at = std::env::temp_dir().join("pengvin-rt-translate.tsv");
            fs::write(&tsv_at, &tsv).unwrap();
            println!("translated: {}", tsv_at.display());
        }
    }

    /// `spirv-val` on `words`, for Vulkan 1.4 as the ray-query tests ask. A validator that cannot
    /// be run is an error, not a pass.
    fn spirv_val(words: &[u32]) -> Result<(), String> {
        use std::io::Write as _;
        use std::process::{Command, Stdio};
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let mut child = Command::new("spirv-val")
            .args(["--target-env", "vulkan1.4"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("spirv-val did not start: {e}"))?;
        // The validator may answer before it has read everything; its verdict is what counts.
        let fed = child.stdin.take().unwrap().write_all(&bytes);
        let out = child.wait_with_output().map_err(|e| format!("spirv-val: {e}"))?;
        if out.status.success() {
            fed.map_err(|e| format!("spirv-val did not read the program: {e}"))
        } else {
            Err(String::from_utf8_lossy(&out.stderr).into_owned())
        }
    }
}
