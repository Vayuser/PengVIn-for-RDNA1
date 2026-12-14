use std::path::Path;
use pengvin_probe::{Condvar, Mutex};
use std::time::{Duration, Instant};
use pengvin_linux::input::pad::{self, Found, Kind, Pad};
use pengvin_linux::input::report::Output;

static WANTED: Mutex<Output> = Mutex::new(Output {
    triggers: [None, None],
    light_bar: None,
});
static CHANGED: Condvar = Condvar::new();
const RESCAN: Duration = Duration::from_secs(2);

pub(crate) fn show(out: Output) {
    let mut wanted = WANTED.lock().unwrap_or_else(|e| e.into_inner());
    if out != *wanted {
        *wanted = out;
        CHANGED.notify_one();
    }
}

pub(crate) fn primary(dualshock: bool) -> Option<Found> {
    pad::scan(Path::new("/dev"), Path::new("/sys"))
        .into_iter()
        .filter_map(|pad| {
            let rank = match pad.kind {
                Kind::DualSense | Kind::DualSenseEdge => u8::from(!pad.is_usb()),
                Kind::DualShock4 if dualshock => 2,
                _ => return None,
            };
            Some((rank, pad))
        })
        .min_by_key(|(rank, _)| *rank)
        .map(|(_, pad)| pad)
}

pub(crate) fn start() -> bool {
    let worker = pengvin_linux::thread::spawn(
        pengvin_linux::thread::Class::Io,
        "pengvin-sony-pad",
        0,
        run,
    );
    if let Err(error) = worker {
        tracing::warn!(%error, "Sony pad: output thread failed to start");
        return false;
    }
    true
}

fn run() {
    let mut device: Option<Pad> = None;
    let mut found = None;
    let mut next_scan = Instant::now();
    loop {
        let now = Instant::now();
        if now >= next_scan {
            next_scan = now + RESCAN;
            let selected = primary(true);
            let changed = selected != found;
            if changed {
                device = None;
            }
            if device.is_none()
                && let Some(pad) = selected.as_ref()
            {
                match Pad::open(pad.clone()) {
                    Ok(open) if open.has_outputs() => {
                        tracing::info!(name = %pad.name, "Sony pad: output reports enabled");
                        device = Some(open);
                    }
                    other if changed => {
                        let reason = other
                            .err()
                            .map(|e| e.to_string())
                            .or_else(|| pad::access_problem(pad));
                        tracing::warn!(name = %pad.name, ?reason, "Sony pad: output reports unavailable");
                    }
                    _ => {}
                }
            }
            found = selected;
        }

        let out = *WANTED.lock().unwrap_or_else(|e| e.into_inner());
        if out != Output::default()
            && let Some(pad) = device.as_mut()
            && let Err(error) = pad.set_outputs(&out)
        {
            tracing::warn!(%error, "Sony pad: output write failed");
            device = None;
        }

        // Release the lock during the wait, and never hold it across device I/O.
        let wanted = WANTED.lock().unwrap_or_else(|e| e.into_inner());
        let _wait = CHANGED
            .wait_timeout_while(
                wanted,
                next_scan.saturating_duration_since(Instant::now()),
                |wanted| *wanted == out,
            )
            .unwrap_or_else(|e| e.into_inner());
    }
}
