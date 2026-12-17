include!(concat!(env!("OUT_DIR"), "/git.rs"));

pub const SHORT: &str = GIT_HASH;
pub const COMMIT: &str = GIT_COMMIT;
pub const BRANCH: &str = GIT_BRANCH;
pub const COUNT: &str = GIT_COUNT;
pub const DATE: &str = COMMIT_DATE;
pub const DIRTY: Option<bool> = GIT_DIRTY;
