use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Write as _};
use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use pengvin_hle::{HleResolver, HostPolicy};
use pengvin_loader::Provenance;
use pengvin_pe::{ImageInfo, ImportSymbol};
use pengvin_win32::Slice;

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
enum FunctionKey {
    Name(String),
    Ordinal(u16),
}

impl From<&ImportSymbol> for FunctionKey {
    fn from(symbol: &ImportSymbol) -> Self {
        match symbol {
            ImportSymbol::Name { name, .. } => Self::Name(name.clone()),
            ImportSymbol::Ordinal(ordinal) => Self::Ordinal(*ordinal),
        }
    }
}

impl fmt::Display for FunctionKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Name(name) if name.starts_with('#') => write!(f, "#{name}"),
            Self::Name(name) => f.write_str(name),
            Self::Ordinal(ordinal) => write!(f, "#{ordinal}"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Class {
    Hle,
    Host,
    Title,
    Missing,
}

impl Class {
    fn name(self) -> &'static str {
        match self {
            Class::Hle => "hle",
            Class::Host => "host",
            Class::Title => "title",
            Class::Missing => "missing",
        }
    }
}

struct Row {
    class: Class,
    slice: Option<Slice>,
    images: BTreeSet<PathBuf>,
}

#[derive(Default)]
struct Census {
    title_dlls: BTreeSet<String>,
    rows: BTreeMap<(String, FunctionKey), Row>,
}

pub fn run(
    paths: Vec<PathBuf>,
    strict: bool,
    list_missing: bool,
    tsv: Option<PathBuf>,
) -> Result<()> {
    let resolver = HleResolver::new(if strict {
        HostPolicy::none()
    } else {
        HostPolicy::default()
    });

    let mut seen = BTreeSet::new();
    let mut failed = Vec::new();
    let mut images = Vec::new();
    for root in &paths {
        for entry in walkdir::WalkDir::new(root) {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) if error.depth() == 0 => {
                    return Err(error).context("cannot scan census input");
                }
                Err(error) => {
                    failed.push(error.to_string());
                    continue;
                }
            };
            let path = entry.path();
            if !entry.file_type().is_file() || !looks_like_pe(path) {
                continue;
            }
            let identity = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
            if !seen.insert(identity) {
                continue;
            }
            match std::fs::read(path)
                .map_err(anyhow::Error::from)
                .and_then(|d| ImageInfo::parse(&d).map_err(anyhow::Error::from))
            {
                Ok(info) => images.push((path.to_path_buf(), info)),
                Err(e) => failed.push(format!("{}: {e}", path.display())),
            }
        }
    }

    let mut census = Census::default();
    for (path, _) in &images {
        census.add_title_image(path);
    }
    for (path, info) in &images {
        census.tally(path, info, &resolver);
    }

    println!(
        "{} images scanned, {} unreadable",
        images.len(),
        failed.len()
    );
    for error in &failed {
        println!("  skipped {error}");
    }
    print!("\n{}", census.dll_table());
    print!("\n{}", census.slice_table());
    if list_missing {
        print!("\n{}", census.missing_list());
    }
    if let Some(path) = tsv {
        std::fs::write(&path, census.tsv())
            .with_context(|| format!("writing {}", path.display()))?;
        println!("\n{} rows written to {}", census.rows.len(), path.display());
    }
    Ok(())
}

fn looks_like_pe(path: &Path) -> bool {
    let mut magic = [0u8; 2];
    std::fs::File::open(path)
        .and_then(|mut f| f.read_exact(&mut magic))
        .is_ok()
        && &magic == b"MZ"
}

impl Census {
    fn add_title_image(&mut self, path: &Path) {
        if let Some(name) = path.file_name() {
            self.title_dlls
                .insert(name.to_string_lossy().to_ascii_lowercase());
        }
    }

    fn classify(&self, resolver: &HleResolver, dll: &str, symbol: &ImportSymbol) -> Class {
        match resolver.classify_by_policy(dll, symbol) {
            Some(Provenance::Hle) => Class::Hle,
            Some(Provenance::Host) => Class::Host,
            _ if self.title_dlls.contains(&dll.to_ascii_lowercase()) => Class::Title,
            _ => Class::Missing,
        }
    }

    fn tally(&mut self, path: &Path, info: &ImageInfo, resolver: &HleResolver) {
        for module in info.imports.iter().chain(&info.delay_imports) {
            let dll = module.dll.to_ascii_lowercase();
            for entry in &module.entries {
                let function = FunctionKey::from(&entry.symbol);
                let key = (dll.clone(), function);
                if !self.rows.contains_key(&key) {
                    let class = self.classify(resolver, &module.dll, &entry.symbol);
                    let host = class == Class::Host;
                    let row = Row {
                        class,
                        slice: host.then(|| pengvin_win32::owner(&dll, &key.1.to_string())),
                        images: BTreeSet::new(),
                    };
                    self.rows.insert(key.clone(), row);
                }
                if let Some(row) = self.rows.get_mut(&key) {
                    row.images.insert(path.to_path_buf());
                }
            }
        }
    }

    fn dll_table(&self) -> String {
        #[derive(Default)]
        struct Dll {
            by_class: BTreeMap<Class, usize>,
            images: BTreeSet<PathBuf>,
        }
        let mut dlls: BTreeMap<&str, Dll> = BTreeMap::new();
        for ((dll, _), row) in &self.rows {
            let entry = dlls.entry(dll).or_default();
            *entry.by_class.entry(row.class).or_default() += 1;
            entry.images.extend(row.images.iter().cloned());
        }
        let classes = [Class::Hle, Class::Host, Class::Title, Class::Missing];
        let mut out = format!(
            "{:<56} {:>6} {:>6} {:>6} {:>6} {:>8} {:>7}\n",
            "dll", "funcs", "hle", "host", "title", "missing", "images"
        );
        let mut totals = [0usize; 4];
        for (dll, s) in &dlls {
            let counts = classes.map(|c| s.by_class.get(&c).copied().unwrap_or(0));
            let funcs: usize = counts.iter().sum();
            let _ = writeln!(
                out,
                "{dll:<56} {funcs:>6} {:>6} {:>6} {:>6} {:>8} {:>7}",
                counts[0],
                counts[1],
                counts[2],
                counts[3],
                s.images.len()
            );
            for (total, count) in totals.iter_mut().zip(counts) {
                *total += count;
            }
        }
        let _ = writeln!(
            out,
            "{:<56} {:>6} {:>6} {:>6} {:>6} {:>8}",
            "TOTAL",
            totals.iter().sum::<usize>(),
            totals[0],
            totals[1],
            totals[2],
            totals[3]
        );
        out
    }

    fn slice_table(&self) -> String {
        let mut slices: BTreeMap<Slice, (usize, BTreeSet<&str>)> = BTreeMap::new();
        for ((dll, _), row) in &self.rows {
            if let Some(slice) = row.slice {
                let entry = slices.entry(slice).or_default();
                entry.0 += 1;
                entry.1.insert(dll);
            }
        }
        let mut out = format!("{:<6} {:>6} {:>5}\n", "slice", "host", "dlls");
        for (slice, (functions, dlls)) in &slices {
            let _ = writeln!(
                out,
                "{:<6} {functions:>6} {:>5}",
                slice.to_string(),
                dlls.len()
            );
        }
        out
    }

    fn missing_list(&self) -> String {
        let listed = |want: &dyn Fn(&Row) -> bool| {
            let mut rows: Vec<_> = self
                .rows
                .iter()
                .filter(|(_, row)| want(row))
                .map(|((dll, function), row)| (row.images.len(), format!("{dll}!{function}")))
                .collect();
            rows.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
            rows
        };
        let mut out = String::from("missing (by number of images using it)\n");
        for (count, name) in listed(&|row| row.class == Class::Missing) {
            let _ = writeln!(out, "  {count:>4}  {name}");
        }
        out
    }

    fn tsv(&self) -> String {
        let mut out = String::from("dll\tfunction\tclass\tslice\timages\n");
        for ((dll, function), row) in &self.rows {
            let slice = row.slice.map_or("-".into(), |s| s.to_string());
            let _ = writeln!(
                out,
                "{dll}\t{function}\t{}\t{slice}\t{}",
                row.class.name(),
                row.images.len()
            );
        }
        out
    }
}
