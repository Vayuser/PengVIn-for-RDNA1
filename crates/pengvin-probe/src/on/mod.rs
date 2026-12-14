mod boundary;
mod emit;
mod region;
mod site;
mod sync;
mod sys;
mod thread;
mod trampoline;

pub use boundary::{code, context, image, name, target, wrap, wrap_table};
pub(crate) use emit::{fact, fact_list};
pub use emit::{Span, Timer, Waiting, begin, begin_with, counter, driver_fact, frame, id, now, raw_ns, tally, tally_time, waiting};
pub use region::Region;
pub use site::{Site, anchor, site_id, sites};
pub use sync::{By, Condvar, Mutex, MutexGuard};
pub use thread::{Options, attach, attached, bare, enter, leave, tid};
pub use trampoline::origin;

#[macro_export]
macro_rules! site {
    ($kind:ident, $name:expr) => {{
        #[used]
        #[unsafe(link_section = "pvprobe_sites")]
        static SITE: $crate::Site = $crate::Site::new($crate::SiteKind::$kind, $name, file!(), line!());
        &SITE
    }};
}

#[macro_export]
macro_rules! span {
    ($name:expr) => {
        $crate::begin($crate::site!(Span, $name))
    };
    ($name:expr, $arg:expr) => {
        $crate::begin_with($crate::site!(Span, $name), ($arg) as u64)
    };
}

#[macro_export]
macro_rules! count {
    ($name:expr, $value:expr) => {
        $crate::counter($crate::site!(Gauge, $name), ($value) as u64)
    };
}

#[macro_export]
macro_rules! total {
    ($name:expr, $value:expr) => {
        $crate::counter($crate::site!(Total, $name), ($value) as u64)
    };
}

#[macro_export]
macro_rules! emit {
    ($name:ident { $($body:tt)* }) => {
        if $crate::attached() {
            $crate::facts::$name { $($body)* }.emit();
        }
    };
    ($name:ident { $($body:tt)* }, $list:expr) => {
        if $crate::attached() {
            $crate::facts::$name { $($body)* }.emit_list($list);
        }
    };
}

#[macro_export]
macro_rules! tally {
    ($name:expr) => {
        $crate::tally_time($crate::site!(TallyTime, $name))
    };
    ($name:expr, $value:expr) => {
        $crate::tally($crate::site!(TallyValue, $name), ($value) as u64)
    };
}
