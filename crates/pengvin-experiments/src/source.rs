use crate::{
    model::{self, Delta, Snapshot},
    storage,
};
use anyhow::{Context, Result, ensure};
use std::{
    collections::HashMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

const INPUTS: &[&str] = &[
    ".cargo",
    "Cargo.lock",
    "Cargo.toml",
    "apps",
    "assets",
    "config",
    "config.example.toml",
    "contract",
    "crates",
    "first-uses",
    "install.sh",
    "mods",
    "patches",
    "rust-toolchain.toml",
];

pub struct Base {
    pub id: String,
    repo: PathBuf,
}
fn git(repo: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.arg("--no-replace-objects")
        .arg("-C")
        .arg(repo)
        .stdin(Stdio::null());
    cmd
}
fn output(cmd: &mut Command) -> Result<Vec<u8>> {
    let out = cmd.output()?;
    ensure!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr).trim()
    );
    Ok(out.stdout)
}
fn text(cmd: &mut Command) -> Result<String> {
    Ok(String::from_utf8(output(cmd)?)?.trim().to_owned())
}

pub fn checkout() -> PathBuf {
    let built = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    if !built.join(".git").exists()
        && let Ok(dir) = std::env::current_dir()
        && dir.join(".git").exists()
        && dir.join("crates/pengvin-experiments/Cargo.toml").is_file()
    {
        return dir;
    }
    built
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RemoteDiscovery {
    Disabled,
}

pub const REMOTE_DISCOVERY_DISABLED: &str =
    "Remote experiment discovery is disabled for the GitHub installer. Local Git checkouts are still supported.";

pub fn remote_discovery() -> RemoteDiscovery {
    RemoteDiscovery::Disabled
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_discovery_is_explicitly_disabled() {
        assert_eq!(remote_discovery(), RemoteDiscovery::Disabled);
        assert!(REMOTE_DISCOVERY_DISABLED.contains("disabled"));
    }
}

pub struct Sources {
    refs: Vec<(PathBuf, String)>,
    history: Option<HashMap<String, usize>>,
}

impl Sources {
    /// Remote discovery is disabled on the GitHub channel. Only local installed/development Git
    /// repositories are visited; this never shells out to the installer or needs the network.
    pub async fn open(checkout: &Path, _refresh: bool) -> Self {
        let installed = storage::data().join("src");
        let refs = vec![
            (installed.clone(), "refs/pengvin/main".into()),
            (installed, "refs/pengvin/unstable".into()),
            (checkout.to_owned(), "refs/remotes/origin/main".into()),
        ];
        Self { refs, history: None }
    }

    pub fn remote_discovery(&self) -> RemoteDiscovery {
        remote_discovery()
    }

    pub fn bases(&self) -> Vec<Base> {
        let mut result = Vec::new();
        for (repo, reference) in &self.refs {
            if let Ok(id) =
                text(git(repo).args(["rev-parse", "--verify", &format!("{reference}^{{tree}}")]))
                && model::hex(&id, 40)
                && !result.iter().any(|b: &Base| b.id == id)
            {
                result.push(Base {
                    id,
                    repo: repo.clone(),
                });
            }
        }
        result
    }

    fn lookup(&mut self, build: &Snapshot) -> Option<Base> {
        let trees = self.history.get_or_insert_with(|| {
            let mut trees = HashMap::new();
            for (i, (repo, reference)) in self.refs.iter().enumerate() {
                if let Ok(ids) = text(git(repo).args([
                    "rev-list",
                    "--no-commit-header",
                    "--format=%T",
                    reference,
                    "--",
                ])) {
                    for id in ids.lines() {
                        trees.entry(id.to_owned()).or_insert(i);
                    }
                }
            }
            trees
        });
        let delta = build
            .deltas
            .iter()
            .filter(|d| trees.contains_key(&d.base))
            .min_by_key(|d| d.bytes)?;
        Some(Base {
            id: delta.base.clone(),
            repo: self.refs[trees[&delta.base]].0.clone(),
        })
    }

    pub async fn resolve(&mut self, build: &Snapshot, known: &[String]) -> Option<Base> {
        let best = build.deltas.iter().min_by_key(|d| d.bytes)?;
        if known.contains(&best.base) {
            return None;
        }
        let base = self.lookup(build);
        base.filter(|b| !known.contains(&b.id))
    }
}

pub fn revision(repo: &Path, name: &str) -> Result<String> {
    let id = text(git(repo).args([
        "rev-parse",
        "--verify",
        "--end-of-options",
        &format!("{name}^{{commit}}"),
    ]))?;
    ensure!(model::hex(&id, 40), "unsupported source repository");
    Ok(id)
}

pub struct Composer<'a> {
    checkout: &'a Path,
    scratch: tempfile::TempDir,
    pinned: HashMap<String, String>,
}

impl<'a> Composer<'a> {
    pub fn new(checkout: &'a Path, bases: &[Base]) -> Result<Self> {
        let scratch = tempfile::tempdir()?;
        output(git(scratch.path()).args(["init", "-q", "--bare"]))?;
        let mut objects = Vec::new();
        for source in std::iter::once(checkout).chain(bases.iter().map(|b| b.repo.as_path())) {
            let path = text(git(source).args([
                "rev-parse",
                "--path-format=absolute",
                "--git-path",
                "objects",
            ]))?;
            ensure!(!path.contains('\n'), "invalid object directory");
            if !objects.contains(&path) {
                objects.push(path);
            }
        }
        fs::write(
            scratch.path().join("objects/info/alternates"),
            objects.join("\n"),
        )?;
        Ok(Self {
            checkout,
            scratch,
            pinned: HashMap::new(),
        })
    }

    pub fn fetch_pr(&mut self, number: u32, baseline: &str) -> Result<()> {
        let remote = text(git(self.checkout).args(["remote", "get-url", "origin"]))?;
        let mut fetch = git(self.scratch.path());
        fetch.args(["fetch", "--no-tags", "--no-write-fetch-head", "--", &remote]);
        let head = format!("refs/pull/{number}/head");
        let mut refs = vec![(head.clone(), head)];
        if baseline == "origin/main" {
            refs.push((baseline.into(), "refs/heads/main".into()));
        }
        for (i, (_, remote)) in refs.iter().enumerate() {
            fetch.arg(format!("{remote}:refs/experiments/pin-{i}"));
        }
        output(&mut fetch).with_context(|| format!("could not fetch PR {number}"))?;
        for (i, (name, _)) in refs.into_iter().enumerate() {
            let rev = revision(self.scratch.path(), &format!("refs/experiments/pin-{i}"))?;
            self.pinned.insert(name, rev);
        }
        Ok(())
    }

    pub fn pin(&mut self, name: &str) -> Result<String> {
        if let Some(rev) = self.pinned.get(name) {
            return Ok(rev.clone());
        }
        let rev =
            revision(self.checkout, name).with_context(|| format!("cannot resolve {name}"))?;
        self.pinned.insert(name.to_owned(), rev.clone());
        Ok(rev)
    }

    pub fn compose(
        &self,
        source: &str,
        instrument: Option<&str>,
        change: Option<&str>,
    ) -> Result<String> {
        let repo = self.scratch.path();
        let mut tree = text(git(repo).args(["rev-parse", &format!("{source}^{{tree}}")]))?;
        for rev in [instrument, change].into_iter().flatten() {
            let base = text(git(repo).args(["merge-base", "--all", source, rev]))
                .context("the selected revisions have no common history")?;
            ensure!(
                model::hex(&base, 40),
                "ambiguous merge base; select an explicit integration revision"
            );
            let merged = git(repo)
                .args([
                    "merge-tree",
                    "--write-tree",
                    "--name-only",
                    "--no-messages",
                    &format!("--merge-base={base}"),
                    &tree,
                    rev,
                ])
                .output()?;
            let result = String::from_utf8(merged.stdout)?;
            ensure!(
                merged.status.success(),
                "cannot integrate the change: {}{}",
                result.lines().skip(1).collect::<Vec<_>>().join(", "),
                String::from_utf8_lossy(&merged.stderr).trim()
            );
            tree = result.trim().into();
            ensure!(model::hex(&tree, 40), "invalid integration tree");
        }
        Ok(tree)
    }

    pub fn patched(&self, tree: &str, patch: &[u8]) -> Result<String> {
        let repo = self.scratch.path();
        output(git(repo).args(["read-tree", tree]))?;
        let mut input = tempfile::tempfile()?;
        input.write_all(patch)?;
        std::io::Seek::rewind(&mut input)?;
        output(
            git(repo)
                .args(["apply", "--cached", "--whitespace=nowarn", "-"])
                .stdin(input),
        )?;
        let next = text(git(repo).arg("write-tree"))?;
        ensure!(
            !self.changed(tree, &next)?.is_empty(),
            "patch makes no change to build inputs"
        );
        Ok(next)
    }

    pub fn with_mesa(&self, tree: &str, from: &str) -> Result<String> {
        let repo = self.scratch.path();
        let patch = text(git(repo).args(["rev-parse", &format!("{from}:patches/mesa.patch")]))
            .context("the selected revision has no patches/mesa.patch")?;
        ensure!(model::hex(&patch, 40), "invalid Mesa patch");
        output(git(repo).args(["read-tree", tree]))?;
        output(git(repo).args([
            "update-index",
            "--add",
            "--cacheinfo",
            "100644",
            &patch,
            "patches/mesa.patch",
        ]))?;
        text(git(repo).arg("write-tree"))
    }

    pub fn changed(&self, from: &str, to: &str) -> Result<Vec<String>> {
        let paths = output(
            git(self.scratch.path())
                .args([
                    "diff",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--no-renames",
                    "--name-only",
                    "-z",
                    from,
                    to,
                    "--",
                ])
                .args(INPUTS),
        )?;
        Ok(paths
            .split(|b| *b == 0)
            .filter(|s| !s.is_empty())
            .map(|s| String::from_utf8_lossy(s).into_owned())
            .collect())
    }

    pub fn file(&self, tree: &str, name: &str) -> Result<Vec<u8>> {
        output(git(self.scratch.path()).args(["cat-file", "blob", &format!("{tree}:{name}")]))
    }

    pub fn prepare(&self, rev: &str, bases: &[Base], folder: &Path) -> Result<Snapshot> {
        storage::folder(folder)?;
        let repo = self.scratch.path();
        let entries = output(git(repo).args(["ls-tree", "-rz", rev, "--"]).args(INPUTS))?;
        ensure!(
            !entries.is_empty()
                && entries
                    .split(|b| *b == 0)
                    .filter(|entry| !entry.is_empty())
                    .all(|entry| entry.starts_with(b"100644 ") || entry.starts_with(b"100755 ")),
            "source contains links or submodules"
        );
        let content = model::digest(&entries)[..40].to_owned();
        let mut deltas = Vec::new();
        for base in bases {
            let patch = output(
                git(repo)
                    .args([
                        "diff",
                        "--no-ext-diff",
                        "--no-textconv",
                        "--no-renames",
                        "--binary",
                        "--full-index",
                        "--no-color",
                        "--src-prefix=a/",
                        "--dst-prefix=b/",
                        &base.id,
                        rev,
                        "--",
                    ])
                    .args(INPUTS),
            )?;
            if patch.len() > model::EXPANDED_LIMIT {
                continue;
            }
            let bytes = zstd::bulk::compress(&patch, 3)?;
            if bytes.len() > model::DELTA_LIMIT {
                continue;
            }
            let payload = model::digest(&bytes);
            let mut partial = tempfile::NamedTempFile::new_in(folder)?;
            partial.write_all(&bytes)?;
            partial.persist(folder.join(&payload))?;
            deltas.push(Delta {
                base: base.id.clone(),
                payload,
                bytes: bytes.len(),
            });
        }
        ensure!(
            !deltas.is_empty(),
            "no public base yields a delta under 1 MiB"
        );
        Ok(Snapshot { content, deltas })
    }
}

pub fn unpack(view: &Path, base: &Base, delta: &Delta, packed: &[u8]) -> Result<()> {
    ensure!(
        base.id == delta.base
            && packed.len() == delta.bytes
            && packed.len() <= model::DELTA_LIMIT
            && model::digest(packed) == delta.payload,
        "source delta did not match the offer"
    );
    fs::write(
        view.join("source.diff"),
        zstd::bulk::decompress(packed, model::EXPANDED_LIMIT)?,
    )?;
    let paths = output(
        git(&base.repo)
            .args(["ls-tree", "--name-only", "-z", &base.id, "--"])
            .args(INPUTS),
    )?;
    let paths = paths
        .split(|b| *b == 0)
        .filter(|s| !s.is_empty())
        .map(std::str::from_utf8)
        .collect::<std::result::Result<Vec<_>, _>>()?;
    ensure!(!paths.is_empty(), "missing base source");
    ensure!(
        git(&base.repo)
            .args(["archive", "--format=tar", &base.id, "--"])
            .args(paths)
            .stdout(fs::File::create(view.join("base.tar"))?)
            .status()?
            .success(),
        "could not read installed source"
    );
    Ok(())
}

pub fn preview(delta: &Delta, bytes: &[u8]) -> Result<String> {
    ensure!(
        bytes.len() == delta.bytes && model::digest(bytes) == delta.payload,
        "source delta did not match the offer"
    );
    let patch = zstd::bulk::decompress(bytes, model::EXPANDED_LIMIT)?;
    Ok(String::from_utf8_lossy(&patch).into_owned())
}

pub fn verify(folder: &Path, expected: &str) -> Result<()> {
    use sha1::{Digest, Sha1};
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let mut dirs = vec![folder.to_owned()];
    let mut files = std::collections::BTreeMap::new();
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            let kind = entry.file_type()?;
            let relative = path.strip_prefix(folder)?;
            ensure!(
                relative.components().count() <= 96
                    && INPUTS.iter().any(|input| relative.starts_with(input)),
                "invalid snapshot path"
            );
            if kind.is_dir() {
                dirs.push(path);
                continue;
            }
            ensure!(kind.is_file(), "invalid snapshot entry");
            let meta = entry.metadata()?;
            ensure!(meta.nlink() == 1, "invalid source file");
            let mode = if meta.permissions().mode() & 0o100 != 0 {
                "100755"
            } else {
                "100644"
            };
            let mut blob = Sha1::new();
            blob.update(format!("blob {}\0", meta.len()));
            std::io::copy(&mut fs::File::open(&path)?, &mut blob)?;
            files.insert(
                relative.as_os_str().as_encoded_bytes().to_vec(),
                format!("{mode} blob {:x}\t", blob.finalize()),
            );
        }
    }
    let mut hash = blake3::Hasher::new();
    for (name, object) in files {
        hash.update(object.as_bytes()).update(&name).update(&[0]);
    }
    ensure!(
        &hash.finalize().to_hex()[..40] == expected,
        "source snapshot mismatch"
    );
    fs::write(folder.join(".snapshot"), expected)?;
    Ok(())
}
