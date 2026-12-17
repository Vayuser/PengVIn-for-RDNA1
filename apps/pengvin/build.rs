use std::process::Command;

fn git(args: &[&str]) -> String {
    Command::new("git")
        .args(args)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| String::from("unknown"))
}

fn main() {
    let hash = git(&["rev-parse", "--short=8", "HEAD"]);
    let commit = git(&["rev-parse", "HEAD"]);
    let branch = git(&["rev-parse", "--abbrev-ref", "HEAD"]);
    let count = git(&["rev-list", "--count", "HEAD"]);
    let commit_date = git(&["log", "-1", "--format=%cs"]);

    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap()).join("git.rs");
    std::fs::write(
        out,
        format!(
            "const GIT_HASH: &str = {hash:?};\nconst GIT_COMMIT: &str = {commit:?};\nconst GIT_BRANCH: &str = {branch:?};\nconst GIT_COUNT: &str = {count:?};\nconst COMMIT_DATE: &str = {commit_date:?};\n"
        ),
    )
    .unwrap();
    for file in ["HEAD", "logs/HEAD"] {
        println!("cargo:rerun-if-changed={}", git(&["rev-parse", "--path-format=absolute", "--git-path", file]));
    }
}
