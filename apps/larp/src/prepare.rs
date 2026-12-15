//! `mangrove-game.exe prepare-shaders`: the launcher's "compile shaders" (`compile.rs`, the Library
//! page's Shaders row). The game's own program in the run folder, with the switches PLAY gives the
//! game (`play::compile_command`) and no window: every pipeline the game's earlier starts recorded
//! goes the way the game's start takes it (`larp_gpu::pipeline::prepare_pipelines`), translated,
//! named, passed over when its blob is known on disk, else made by the driver for its blob. The
//! blobs, their names and the driver's own cache (by the program's path) are then the ones the
//! next start finds: it waits for none of them.
//!
//! It prints `prepared N of M` about four times a second and its counts at the end, which the
//! launcher reads. It ends early, keeping what was written, when the stop file appears or the
//! launcher that started it is gone. `--count`: what it would make, nothing made.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::Result;

/// The records of earlier starts, beside the blobs (`larp_gpu::pipeline::created`).
pub const RECORDS: &str = "created-pipelines.bin";

pub fn command(stop: Option<PathBuf>, parent: Option<u32>, count: bool) -> Result<()> {
    let cfg = larp_core::Config::load()?;
    // As the game's start (`run.rs`): the translations' cache, the pipelines' beside it, our
    // replacement shaders.
    let shaders = cfg.cache_subdir("shaders")?;
    let records = shaders.with_file_name("pipelines").join(RECORDS);
    if !records.is_file() {
        say("no records");
        return Ok(());
    }
    if crate::once::holder(crate::once::GAME).is_some() {
        say("game running");
        return Ok(());
    }
    larp_hle::modules::d3d12x::use_shader_cache(shaders);
    larp_hle::modules::d3d12x::shader_replace::open().map_err(anyhow::Error::msg)?;
    if count {
        let (left, known) = larp_gpu::pipeline::pipelines_to_prepare();
        say(&format!("to compile {left} known {known}"));
        return Ok(());
    }
    let parent = parent.and_then(Parent::open);
    let stop_now = || stop.as_deref().is_some_and(Path::exists) || parent.as_ref().is_some_and(Parent::gone);
    let began = Instant::now();
    let mut last = (u64::MAX, u64::MAX);
    let done = larp_gpu::pipeline::prepare_pipelines(&stop_now, &mut |made, of| {
        if (made, of) != last {
            last = (made, of);
            say(&format!("prepared {made} of {of}"));
        }
    });
    say(&format!("prepared {} of {}", done.made, done.of));
    say(&format!(
        "done: made {} of {}, compiled {}, passed over {}, left out {}, failed {}, not written {}, stopped {}, {:.0} s",
        done.made,
        done.of,
        done.compiled,
        done.passed_over,
        done.left_out,
        done.failed,
        done.not_written,
        done.stopped,
        began.elapsed().as_secs_f64()
    ));
    Ok(())
}

/// A line for the launcher, at once.
fn say(line: &str) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

/// The launcher that started this, watched: gone, this ends as if stopped.
struct Parent(windows_sys::Win32::Foundation::HANDLE);

impl Parent {
    fn open(pid: u32) -> Option<Parent> {
        use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE};
        // SAFETY: a plain call; the handle is closed on drop.
        let h = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
        (!h.is_null()).then_some(Parent(h))
    }

    fn gone(&self) -> bool {
        use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
        use windows_sys::Win32::System::Threading::WaitForSingleObject;
        // SAFETY: our own open handle.
        unsafe { WaitForSingleObject(self.0, 0) == WAIT_OBJECT_0 }
    }
}

impl Drop for Parent {
    fn drop(&mut self) {
        // SAFETY: our own open handle, closed once.
        unsafe { windows_sys::Win32::Foundation::CloseHandle(self.0) };
    }
}
