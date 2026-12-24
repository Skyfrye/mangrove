//! The index data step of the indexed mesh forms at a submission (`LARP_MESHVS_INDEXED=2`,
//! `crate::meshvs::feed`): a list of ours in front of the first title list that has jobs, for the
//! jobs of all lists behind it that it can feed, and another where one cannot be.

use std::sync::Mutex;

use windows::Win32::Graphics::Direct3D12::ID3D12CommandList;
use windows::core::Interface;

use super::{Host, HostList, Small, keep_small};
use crate::meshvs::feed;

/// One open list held back from the first step on, for a step no other can be had for.
static SPARE: Mutex<Option<Small>> = Mutex::new(None);

/// The list of a step. Without one the calls it feeds would draw what is left in their records, by
/// index data that is other calls' by now: where the spare one is gone too the run ends instead.
fn list_of_step(host: &Host) -> Small {
    let mut spare = SPARE.lock().unwrap_or_else(|e| e.into_inner());
    match host.small_list_of(false) {
        Some(small) => {
            if spare.is_none() {
                *spare = host.small_list_of(false);
            }
            small
        }
        None => spare.take().unwrap_or_else(|| super::fail(format_args!("no host list for an index data step"))),
    }
}

/// The steps of a submission's lists, gathered while they are put in order.
#[derive(Default)]
pub(super) struct Steps {
    /// The step in front of a list that was put in order, open until its last list is known.
    open: Option<(Small, feed::Batch)>,
}

impl Steps {
    /// Before `list` is put behind the lists of submission `number`: the list to put in front of it,
    /// if a step begins there. `filled`: a prelude with fills stands in front of it.
    pub(super) fn before(&mut self, host: &Host, number: u64, list: &HostList, filled: bool) -> Option<ID3D12CommandList> {
        feed::step()?;
        let held = list.feed.held();
        let mut begun = None;
        if held.jobs() != 0 {
            let why = match &self.open {
                None => Some(feed::Why::First),
                Some((_, batch)) => batch.refuses(&held, filled),
            };
            if let Some(why) = why {
                self.close(number);
                // (a list with jobs has their heap)
                let Some(batch) = feed::Batch::new(&held, why) else { super::fail(format_args!("an index data step has no view heap")) };
                let small = list_of_step(host);
                crate::cardzones::layer(&small.1, false, "layer: index data step");
                begun = small.1.cast().ok();
                self.open = Some((small, batch));
            }
            if let Some((_, batch)) = &mut self.open {
                batch.take(&held);
            }
        }
        if let Some((_, batch)) = &mut self.open {
            batch.passed(&held);
        }
        begun
    }

    /// Every list the open step feeds is known: it is recorded and closed.
    pub(super) fn close(&mut self, number: u64) {
        let Some((small, batch)) = self.open.take() else { return };
        let Some(step) = feed::step() else { return };
        batch.done();
        let list = &small.1;
        let recorded = list.cast().and_then(|list7| {
            // SAFETY: an open list of ours; the lists of the submission hold the heap, its table and the
            // buffers of the counts until they have run, as they do their jobs.
            unsafe {
                step.record(list, &batch.heap, larp_shader::emit::heap_view_slot(), feed::ROOM, &batch.spans, batch.alone, &mut |w| {
                    crate::barriers::feed_wait(&list7, w);
                })
            }
        });
        crate::cardzones::layer_close(list);
        // SAFETY: an open list of ours.
        if let Err(e) = recorded.and_then(|()| unsafe { list.Close() }) {
            super::fail(format_args!("an index data step did not record ({e})"));
        }
        keep_small(number, small, Vec::new());
    }
}
