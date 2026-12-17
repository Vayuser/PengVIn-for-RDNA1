use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Write};
use std::path::Path;

use crate::schema::{self, Table, Type};

pub const FILE_MAGIC: &[u8; 8] = b"PVPROF2\n";
pub const TRAILER_MAGIC: &[u8; 8] = b"PVPROFIX";
pub const BLOCK_MAGIC: u32 = 0x4b4c_4250;
pub const FILE_HEADER: usize = 16;
pub const BLOCK_HEADER: usize = 48;
pub const TRAILER: usize = 16;
const RAW: u16 = 0;
const DEFLATE: u16 = 1;
const SMALL: usize = 96;

pub fn put_varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push(value as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

pub fn take_varint(bytes: &[u8], at: &mut usize) -> Option<u64> {
    let (mut value, mut shift) = (0u64, 0);
    loop {
        let byte = *bytes.get(*at)?;
        *at += 1;
        value |= u64::from(byte & 0x7f) << shift;
        if byte < 0x80 {
            return Some(value);
        }
        shift += 7;
        if shift > 63 {
            return None;
        }
    }
}

fn zigzag(value: i64) -> u64 {
    ((value << 1) ^ (value >> 63)) as u64
}

fn unzigzag(value: u64) -> i64 {
    (value >> 1) as i64 ^ -((value & 1) as i64)
}

#[derive(Clone, Debug)]
pub enum Column {
    Numbers(Vec<u64>),
    Bytes(Vec<u8>),
    Texts(Vec<String>),
}

impl Column {
    fn empty(kind: Type) -> Self {
        match kind {
            Type::Unsigned | Type::Delta => Self::Numbers(Vec::new()),
            Type::Byte => Self::Bytes(Vec::new()),
            Type::Text => Self::Texts(Vec::new()),
        }
    }

    fn encode(&self, kind: Type, out: &mut Vec<u8>) {
        let mut body = Vec::new();
        match (self, kind) {
            (Self::Numbers(values), Type::Unsigned) => {
                for &value in values {
                    put_varint(&mut body, value);
                }
            }
            (Self::Numbers(values), Type::Delta) => {
                let mut last = 0u64;
                for &value in values {
                    put_varint(&mut body, zigzag(value.wrapping_sub(last) as i64));
                    last = value;
                }
            }
            (Self::Bytes(bytes), Type::Byte) => body.extend_from_slice(bytes),
            (Self::Texts(texts), Type::Text) => {
                for text in texts {
                    put_varint(&mut body, text.len() as u64);
                }
                for text in texts {
                    body.extend_from_slice(text.as_bytes());
                }
            }
            _ => unreachable!("a column of another type than its schema's"),
        }
        put_varint(out, body.len() as u64);
        out.extend_from_slice(&body);
    }

    fn decode(kind: Type, body: &[u8], count: usize) -> Option<Self> {
        let mut at = 0;
        Some(match kind {
            Type::Unsigned => {
                let mut values = Vec::new();
                while at < body.len() {
                    values.push(take_varint(body, &mut at)?);
                }
                Self::Numbers(values)
            }
            Type::Delta => {
                let mut values = Vec::new();
                let mut last = 0u64;
                while at < body.len() {
                    last = last.wrapping_add(unzigzag(take_varint(body, &mut at)?) as u64);
                    values.push(last);
                }
                Self::Numbers(values)
            }
            Type::Byte => Self::Bytes(body.to_vec()),
            Type::Text => {
                let lens: Vec<usize> = (0..count).map(|_| take_varint(body, &mut at).map(|len| len as usize)).collect::<Option<_>>()?;
                let mut texts = Vec::with_capacity(count);
                for len in lens {
                    texts.push(String::from_utf8_lossy(body.get(at..at + len)?).into_owned());
                    at += len;
                }
                Self::Texts(texts)
            }
        })
    }
}

pub struct Rows {
    table: &'static Table,
    columns: Vec<Column>,
    pub count: u32,
}

impl Rows {
    pub fn new(table: &'static Table) -> Self {
        Self { table, columns: table.columns.iter().map(|&(_, kind)| Column::empty(kind)).collect(), count: 0 }
    }

    pub fn numbers(&mut self, column: usize) -> &mut Vec<u64> {
        match &mut self.columns[column] {
            Column::Numbers(values) => values,
            _ => unreachable!("not a column of numbers"),
        }
    }

    pub fn bytes(&mut self, column: usize) -> &mut Vec<u8> {
        match &mut self.columns[column] {
            Column::Bytes(values) => values,
            _ => unreachable!("not a column of bytes"),
        }
    }

    pub fn texts(&mut self, column: usize) -> &mut Vec<String> {
        match &mut self.columns[column] {
            Column::Texts(values) => values,
            _ => unreachable!("not a column of texts"),
        }
    }

    pub fn list(&mut self, at: usize, values: &[u64]) {
        self.numbers(at).push(values.len() as u64);
        match &mut self.columns[at + 1] {
            Column::Numbers(column) => column.extend_from_slice(values),
            Column::Bytes(column) => column.extend(values.iter().map(|&value| value as u8)),
            Column::Texts(_) => unreachable!("a list of texts"),
        }
    }

    pub fn push(&mut self, at: usize, value: u64) {
        match &mut self.columns[at] {
            Column::Numbers(column) => column.push(value),
            Column::Bytes(column) => column.push(value as u8),
            Column::Texts(_) => unreachable!("a number in a column of texts"),
        }
    }

    pub fn len(&self) -> usize {
        self.count as usize
    }

    pub fn row(&mut self, numbers: &[u64], texts: &[&str]) {
        let (mut number, mut text) = (numbers.iter(), texts.iter());
        for column in &mut self.columns {
            match column {
                Column::Numbers(values) => values.push(*number.next().expect("a number for each column of numbers")),
                Column::Bytes(values) => values.push(*number.next().expect("a number for each column of bytes") as u8),
                Column::Texts(values) => values.push((*text.next().expect("a text for each column of texts")).to_owned()),
            }
        }
        self.count += 1;
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    pub fn kind(&self) -> u16 {
        self.table.kind
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for (column, &(_, kind)) in self.columns.iter().zip(self.table.columns) {
            column.encode(kind, &mut out);
        }
        out
    }

    pub fn clear(&mut self) {
        *self = Self::new(self.table);
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Entry {
    pub offset: u64,
    pub kind: u16,
    pub stream: u32,
    pub count: u32,
    pub t0: u64,
    pub t1: u64,
}

pub struct Packed {
    header: [u8; BLOCK_HEADER],
    payload: Vec<u8>,
    entry: Entry,
}

pub fn pack(kind: u16, stream: u32, count: u32, t0: u64, t1: u64, raw: &[u8]) -> Packed {
    let (codec, payload) = if raw.len() < SMALL {
        (RAW, raw.to_vec())
    } else {
        let mut compressor = libdeflater::Compressor::new(libdeflater::CompressionLvl::new(6).expect("level 6"));
        let mut out = vec![0u8; compressor.deflate_compress_bound(raw.len())];
        match compressor.deflate_compress(raw, &mut out) {
            Ok(len) if len < raw.len() => {
                out.truncate(len);
                (DEFLATE, out)
            }
            _ => (RAW, raw.to_vec()),
        }
    };
    let mut header = [0u8; BLOCK_HEADER];
    header[0..4].copy_from_slice(&BLOCK_MAGIC.to_le_bytes());
    header[4..6].copy_from_slice(&kind.to_le_bytes());
    header[6..8].copy_from_slice(&codec.to_le_bytes());
    header[8..12].copy_from_slice(&stream.to_le_bytes());
    header[12..16].copy_from_slice(&count.to_le_bytes());
    header[16..24].copy_from_slice(&t0.to_le_bytes());
    header[24..32].copy_from_slice(&t1.to_le_bytes());
    header[32..36].copy_from_slice(&(raw.len() as u32).to_le_bytes());
    header[36..40].copy_from_slice(&(payload.len() as u32).to_le_bytes());
    header[40..44].copy_from_slice(&libdeflater::crc32(&payload).to_le_bytes());
    let head = libdeflater::crc32(&header[..44]);
    header[44..48].copy_from_slice(&head.to_le_bytes());
    Packed { header, payload, entry: Entry { offset: 0, kind, stream, count, t0, t1 } }
}

pub struct Writer {
    file: File,
    at: u64,
    entries: Vec<Entry>,
    pub events: u64,
}

impl Writer {
    pub fn create(path: &Path) -> io::Result<Self> {
        let mut file = File::create(path)?;
        let mut header = [0u8; FILE_HEADER];
        header[..8].copy_from_slice(FILE_MAGIC);
        file.write_all(&header)?;
        let mut writer = Self { file, at: FILE_HEADER as u64, entries: Vec::new(), events: 0 };
        let mut raw = Vec::new();
        let tables: Vec<&Table> = schema::all_tables().collect();
        put_varint(&mut raw, tables.len() as u64);
        for table in &tables {
            put_varint(&mut raw, u64::from(table.kind));
            put_varint(&mut raw, table.name.len() as u64);
            raw.extend_from_slice(table.name.as_bytes());
            put_varint(&mut raw, table.columns.len() as u64);
            for (name, kind) in table.columns.iter() {
                raw.push(kind.code());
                put_varint(&mut raw, name.len() as u64);
                raw.extend_from_slice(name.as_bytes());
            }
        }
        writer.append(pack(schema::SCHEMA, 0, tables.len() as u32, 0, 0, &raw))?;
        writer.rows(&schema::fact_schema(), 0, 0, 0)?;
        Ok(writer)
    }

    pub fn append(&mut self, mut packed: Packed) -> io::Result<()> {
        self.file.write_all(&packed.header)?;
        self.file.write_all(&packed.payload)?;
        packed.entry.offset = self.at;
        self.at += (BLOCK_HEADER + packed.payload.len()) as u64;
        self.entries.push(packed.entry);
        Ok(())
    }

    pub fn rows(&mut self, rows: &Rows, stream: u32, t0: u64, t1: u64) -> io::Result<()> {
        if rows.is_empty() {
            return Ok(());
        }
        self.append(pack(rows.kind(), stream, rows.count, t0, t1, &rows.encode()))
    }

    pub fn bytes(&self) -> u64 {
        self.at
    }

    pub fn has_rows(&self, kind: u16) -> bool {
        self.entries.iter().any(|entry| entry.kind == kind && entry.count > 0)
    }

    pub fn finish(mut self) -> io::Result<u64> {
        let mut index = Rows::new(&schema::INDEX);
        for entry in &self.entries {
            index.row(&[entry.offset, u64::from(entry.kind), u64::from(entry.stream), u64::from(entry.count), entry.t0, entry.t1], &[]);
        }
        let at = self.at;
        self.rows(&index, 0, 0, 0)?;
        let mut trailer = [0u8; TRAILER];
        trailer[..8].copy_from_slice(&at.to_le_bytes());
        trailer[8..].copy_from_slice(TRAILER_MAGIC);
        self.file.write_all(&trailer)?;
        self.file.sync_all()?;
        Ok(self.at + TRAILER as u64)
    }
}

pub struct Decoded {
    pub count: usize,
    columns: HashMap<String, Column>,
}

static NO_NUMBERS: Vec<u64> = Vec::new();
static NO_BYTES: Vec<u8> = Vec::new();
static NO_TEXTS: Vec<String> = Vec::new();

impl Decoded {
    pub fn numbers(&self, name: &str) -> &[u64] {
        match self.columns.get(name) {
            Some(Column::Numbers(values)) => values,
            _ => &NO_NUMBERS,
        }
    }

    pub fn bytes(&self, name: &str) -> &[u8] {
        match self.columns.get(name) {
            Some(Column::Bytes(values)) => values,
            _ => &NO_BYTES,
        }
    }

    pub fn texts(&self, name: &str) -> &[String] {
        match self.columns.get(name) {
            Some(Column::Texts(values)) => values,
            _ => &NO_TEXTS,
        }
    }
}

struct Described {
    name: String,
    columns: Vec<(String, Type)>,
}

pub struct Reader {
    map: *const u8,
    len: usize,
    described: HashMap<u16, Described>,
    pub entries: Vec<Entry>,
    pub whole: bool,
}

// SAFETY: `map` is the reader's own private read-only mapping, never written and unmapped only
// on drop, so it may move to another thread.
unsafe impl Send for Reader {}
// SAFETY: as above, `&Reader` only reads the mapping.
unsafe impl Sync for Reader {}

impl Reader {
    pub fn open(path: &Path) -> io::Result<Self> {
        use std::os::fd::AsRawFd;
        let file = File::open(path)?;
        let len = file.metadata()?.len() as usize;
        let bad = |what: &str| io::Error::new(io::ErrorKind::InvalidData, format!("{}: {what}", path.display()));
        if len < FILE_HEADER {
            return Err(bad("not a recording"));
        }
        // SAFETY: a new mapping where the kernel chooses, of an open descriptor; nothing of ours
        // is replaced.
        let map = unsafe { libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ, libc::MAP_PRIVATE, file.as_raw_fd(), 0) };
        if map == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        let mut reader = Self { map: map.cast(), len, described: HashMap::new(), entries: Vec::new(), whole: false };
        if &reader.data()[..8] == b"PVPROF1\n" {
            return Err(bad("recorded before facts had a schema; record it again"));
        }
        if &reader.data()[..8] != FILE_MAGIC {
            return Err(bad("not a recording"));
        }
        let first = reader.header(FILE_HEADER as u64).ok_or_else(|| bad("no schema"))?;
        reader.describe(&reader.raw(&first).ok_or_else(|| bad("no schema"))?).ok_or_else(|| bad("no schema"))?;
        if !reader.index() {
            reader.scan();
        }
        Ok(reader)
    }

    fn data(&self) -> &[u8] {
        // SAFETY: `open` mapped `len` readable bytes that live until drop. The recording is a
        // finished one: truncating the file under the mapping would fault the read.
        unsafe { std::slice::from_raw_parts(self.map, self.len) }
    }

    fn header(&self, offset: u64) -> Option<(Entry, u16, usize, usize)> {
        let data = self.data();
        let at = offset as usize;
        let head = data.get(at..at.checked_add(BLOCK_HEADER)?)?;
        let word = |i: usize| u32::from_le_bytes(head[i..i + 4].try_into().expect("four bytes"));
        let long = |i: usize| u64::from_le_bytes(head[i..i + 8].try_into().expect("eight bytes"));
        if word(0) != BLOCK_MAGIC || libdeflater::crc32(&head[..44]) != word(44) {
            return None;
        }
        let entry = Entry {
            offset,
            kind: u16::from_le_bytes([head[4], head[5]]),
            stream: word(8),
            count: word(12),
            t0: long(16),
            t1: long(24),
        };
        let stored = word(36) as usize;
        (at + BLOCK_HEADER + stored <= data.len()).then_some((entry, u16::from_le_bytes([head[6], head[7]]), word(32) as usize, stored))
    }

    fn raw(&self, (entry, codec, raw_len, stored): &(Entry, u16, usize, usize)) -> Option<Vec<u8>> {
        let at = entry.offset as usize + BLOCK_HEADER;
        let payload = &self.data()[at..at + stored];
        let crc = u32::from_le_bytes(self.data()[at - 8..at - 4].try_into().ok()?);
        if libdeflater::crc32(payload) != crc {
            return None;
        }
        match *codec {
            RAW => Some(payload.to_vec()),
            DEFLATE => {
                let mut out = vec![0u8; *raw_len];
                let len = libdeflater::Decompressor::new().deflate_decompress(payload, &mut out).ok()?;
                (len == *raw_len).then_some(out)
            }
            _ => None,
        }
    }

    fn describe(&mut self, raw: &[u8]) -> Option<()> {
        let mut at = 0;
        let text = |at: &mut usize| -> Option<String> {
            let len = take_varint(raw, at)? as usize;
            let text = String::from_utf8_lossy(raw.get(*at..*at + len)?).into_owned();
            *at += len;
            Some(text)
        };
        for _ in 0..take_varint(raw, &mut at)? {
            let kind = take_varint(raw, &mut at)? as u16;
            let name = text(&mut at)?;
            let mut columns = Vec::new();
            for _ in 0..take_varint(raw, &mut at)? {
                let code = *raw.get(at)?;
                at += 1;
                columns.push((text(&mut at)?, Type::from_code(code)?));
            }
            self.described.insert(kind, Described { name, columns });
        }
        Some(())
    }

    fn index(&mut self) -> bool {
        let data = self.data();
        let trailer = &data[self.len - TRAILER..];
        if &trailer[8..] != TRAILER_MAGIC {
            return false;
        }
        let offset = u64::from_le_bytes(trailer[..8].try_into().expect("eight bytes"));
        let Some(index) = self.header(offset).filter(|(entry, ..)| entry.kind == schema::INDEX.kind) else {
            return false;
        };
        let Some(rows) = self.decode_at(&index) else {
            return false;
        };
        let column = |name: &str| rows.numbers(name).to_vec();
        let (offsets, kinds, streams, counts, t0s, t1s) =
            (column("offset"), column("kind"), column("stream"), column("count"), column("t0"), column("t1"));
        self.entries = (0..rows.count)
            .map(|i| Entry {
                offset: offsets[i],
                kind: kinds[i] as u16,
                stream: streams[i] as u32,
                count: counts[i] as u32,
                t0: t0s[i],
                t1: t1s[i],
            })
            .collect();
        self.whole = true;
        true
    }

    fn scan(&mut self) {
        let mut at = FILE_HEADER as u64;
        let mut entries = Vec::new();
        while let Some((entry, _, _, stored)) = self.header(at) {
            if entry.kind != schema::INDEX.kind {
                entries.push(entry);
            }
            at += (BLOCK_HEADER + stored) as u64;
        }
        self.entries = entries;
    }

    fn decode_at(&self, block: &(Entry, u16, usize, usize)) -> Option<Decoded> {
        let raw = self.raw(block)?;
        let described = self.described.get(&block.0.kind)?;
        let count = block.0.count as usize;
        let mut columns = HashMap::new();
        let mut at = 0;
        for (name, kind) in &described.columns {
            let len = take_varint(&raw, &mut at)? as usize;
            let body = raw.get(at..at + len)?;
            at += len;
            columns.insert(name.clone(), Column::decode(*kind, body, count)?);
        }
        Some(Decoded { count, columns })
    }

    pub fn decode(&self, entry: &Entry) -> Option<Decoded> {
        self.decode_at(&self.header(entry.offset)?)
    }

    pub fn blocks(&self, kind: u16) -> impl Iterator<Item = &Entry> {
        self.entries.iter().filter(move |entry| entry.kind == kind)
    }

    pub fn tables(&self, kind: u16) -> impl Iterator<Item = (&Entry, Decoded)> {
        self.blocks(kind).filter_map(|entry| Some((entry, self.decode(entry)?)))
    }

    pub fn bytes(&self) -> u64 {
        self.len as u64
    }

    pub fn held(&self) -> Vec<(String, usize, u64, u64)> {
        let mut by: HashMap<u16, (usize, u64, u64)> = HashMap::new();
        for entry in &self.entries {
            let stored = self.header(entry.offset).map_or(0, |(.., stored)| stored as u64);
            let held = by.entry(entry.kind).or_default();
            *held = (held.0 + 1, held.1 + u64::from(entry.count), held.2 + stored);
        }
        let mut out: Vec<(String, usize, u64, u64)> = by
            .into_iter()
            .map(|(kind, (blocks, rows, bytes))| (self.described.get(&kind).map_or_else(|| format!("table {kind}"), |described| described.name.clone()), blocks, rows, bytes))
            .collect();
        out.sort_by(|a, b| b.3.cmp(&a.3).then_with(|| a.0.cmp(&b.0)));
        out
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        // SAFETY: the mapping `open` made, whose slices all borrowed `self`.
        unsafe { libc::munmap(self.map.cast_mut().cast(), self.len) };
    }
}
