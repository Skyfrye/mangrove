//! One tracing setup for every binary.
//!
//! Filter with `LARP_LOG` (falls back to `RUST_LOG`), e.g.
//! `LARP_LOG=larp_loader=trace,info`. A plain release build logs info
//! and above whatever the filter asks for; a build with the `diagnostics`
//! feature can log every level and by default logs the layer's own debug
//! lines too.
//!
//! # Levels
//!
//! - `error`: something failed and has consequences the layer cannot
//!   cover (the device is removed, a call with no fallback fails).
//! - `warn`: something went wrong or is not supported and the layer fell
//!   back in a way that may show (a feature refused, a file missing, a view
//!   left null). Once per kind, with a count if it repeats; never for an
//!   expected event.
//! - `info`, what a release build shows: what is running (build, console,
//!   title, device, the settings and switches in effect, the upscaler),
//!   milestones (the world is running, the title exited), and the periodic
//!   frame line with the presents' timing. A few dozen lines at the start,
//!   then a few lines each report.
//! - `debug`, what a diagnostics build shows: the periodic reports of
//!   counters, once-per-kind notes, the debugging switches' states, and
//!   events that come at most a few hundred times a run.
//! - `trace`: one line per object, call or frame beyond that; shown only
//!   when `LARP_LOG` asks for it.
//!
//! # Form
//!
//! - A message starts with its subject and a colon (`copy queue: ...`,
//!   `pipelines: ...`): the thing it is about, in plain words, not the
//!   module, which the target already names.
//! - Then what happened, in plain words. A report says what it counts and
//!   over what (`per frame`, `since the last line`).
//! - Every number has a label and a unit (`sent 12.3 MB/frame`,
//!   `waited 0.4 ms`); identifiers are fields (`hash=...`).
//! - No history and no commentary: no "as before", run names, or why the
//!   code is as it is. That is for comments.
//! - A count that shows a wrong premise when it is not 0 says `expected 0`.
//! - A long report continues on lines indented two spaces; no line much
//!   past 200 characters.

use std::cell::RefCell;
use std::io::Write;
use std::sync::{OnceLock, mpsc};

use tracing_subscriber::EnvFilter;
use tracing_subscriber::filter::LevelFilter;
use tracing_subscriber::fmt::writer::MakeWriterExt;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

thread_local! {
    /// The info lines this thread has logged since [`frame_report`], while one is open.
    static REPORT: RefCell<Option<Vec<u8>>> = const { RefCell::new(None) };
}

/// `LARP_LOG_OFF_THREAD=1` (off by default): the periodic reports a thread opens with [`frame_report`] (the
/// once-a-second frame line on the presenting thread) are written to stderr by a thread of their own, so a slow
/// pipe (the launcher's) or a slow log file does not hold up the next present. Warnings, errors and the lines
/// outside a report go to stderr at once as before. At most eight reports wait; the rest are skipped and counted.
/// Lines of one report stay together; their order against other threads' lines can change. Port of
/// larpcity/larp 65de506563 (#229), GPL-3.0.
fn off_thread() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_LOG_OFF_THREAD").is_ok_and(|v| v.trim() == "1"))
}

/// The writer of info lines: into the open report of this thread, else to stderr as ever.
struct InfoWriter;

impl Write for InfoWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let buffered = REPORT.try_with(|slot| {
            let mut slot = slot.borrow_mut();
            let Some(batch) = slot.as_mut() else {
                return false;
            };
            batch.extend_from_slice(bytes);
            true
        });
        if matches!(buffered, Ok(true)) { Ok(bytes.len()) } else { std::io::stderr().write(bytes) }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Collects this thread's info lines until the guard drops, then hands them to the reporting thread (with
/// `LARP_LOG_OFF_THREAD=1`; otherwise it does nothing). A nested scope joins the open one.
#[must_use]
pub fn frame_report() -> impl Drop {
    struct Guard(bool, std::marker::PhantomData<std::rc::Rc<()>>);
    impl Drop for Guard {
        fn drop(&mut self) {
            if self.0
                && let Some(batch) = REPORT.take().filter(|b| !b.is_empty())
            {
                submit(batch);
            }
        }
    }
    Guard(
        off_thread()
            && REPORT.with_borrow_mut(|slot| {
                if slot.is_some() {
                    return false;
                }
                *slot = Some(Vec::new());
                true
            }),
        std::marker::PhantomData,
    )
}

fn submit(batch: Vec<u8>) {
    // At most eight reports wait even if the reader stops entirely.
    const BACKLOG: usize = 8;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    static OMITTED: AtomicU64 = AtomicU64::new(0);
    static QUEUE: OnceLock<Option<mpsc::SyncSender<Vec<u8>>>> = OnceLock::new();
    let queue = QUEUE.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(BACKLOG);
        std::thread::Builder::new()
            .name("frame reports".into())
            .spawn(move || {
                for report in rx {
                    let _ = std::io::stderr().write_all(&report);
                    let missed = OMITTED.swap(0, Relaxed);
                    if missed != 0 {
                        let _ = writeln!(std::io::stderr(), "frame reports: skipped {missed} reports while stderr was busy");
                    }
                }
            })
            .ok()
            .map(|_| tx)
    });
    if let Some(queue) = queue {
        if queue.try_send(batch).is_err() {
            OMITTED.fetch_add(1, Relaxed);
        }
    } else {
        let _ = std::io::stderr().write_all(&batch);
    }
}

/// The most verbose level this build can log.
const CAP: LevelFilter = if cfg!(feature = "diagnostics") {
    LevelFilter::TRACE
} else {
    LevelFilter::INFO
};

/// The filter without `LARP_LOG`: info, and in a diagnostics build the
/// debug lines of the layer's own crates (every target starting `larp`).
const DEFAULT: &str = if cfg!(feature = "diagnostics") {
    "info,larp=debug"
} else {
    "info"
};

pub fn init() {
    let filter = std::env::var("LARP_LOG")
        .or_else(|_| std::env::var("RUST_LOG"))
        .ok()
        .and_then(|v| EnvFilter::try_new(v).ok())
        .unwrap_or_else(|| EnvFilter::new(DEFAULT));
    let _ = tracing_subscriber::registry()
        .with(CAP)
        .with(filter)
        .with(
            tracing_subscriber::fmt::layer()
                .with_target(true)
                .with_writer(
                    std::io::stderr.with_filter(|metadata| LevelFilter::INFO != *metadata.level()).or_else(|| InfoWriter),
                ),
        )
        .try_init();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_of_an_open_report_are_kept_and_others_go_on() {
        let mut writer = InfoWriter;
        REPORT.set(Some(Vec::new()));
        writer.write_all(b"first ").unwrap();
        writer.write_all(b"second").unwrap();
        assert_eq!(REPORT.take().as_deref(), Some(b"first second".as_slice()));
        // With none open nothing is kept (the line goes to stderr).
        writer.write_all(b"").unwrap();
        assert!(REPORT.take().is_none());
    }

    #[test]
    fn the_guard_does_nothing_without_the_switch() {
        if !off_thread() {
            let _report = frame_report();
            assert!(REPORT.take().is_none());
        }
    }
}
