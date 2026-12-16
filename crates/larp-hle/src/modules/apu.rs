//! The console's audio decoder (`xapu.dll`): Opus packets in, float PCM out.
//!
//! A title connects once for one kind of processing, gets a block of memory
//! for its packets and output, and then queues per-stream commands
//! (activate, process, reset, deactivate) and dequeues one result per
//! command. We decode each command when it is queued, so its result is ready
//! at once; the order of results is the order of commands. With
//! `LARP_AUDIO_ASYNC=1` ([`asynchronous`]) the commands run on the layer's
//! own decoder threads instead, as the console's decoder runs beside the
//! title: a result is dequeued once it is done, in the order of commands.
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::alloc::Layout;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};

use opus_pure::OpusDecoder;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::Threading::{CreateEventW, SetEvent};

use super::xasync::E_INVALIDARG;
use super::xgameruntime::{HRESULT, S_OK};
use crate::{HleModule, hle_export};

const E_FAIL: HRESULT = 0x8000_4005_u32 as i32;
const E_NOTIMPL: HRESULT = 0x8000_4001_u32 as i32;
const E_OUTOFMEMORY: HRESULT = 0x8007_000E_u32 as i32;
const QUEUE_FULL: HRESULT = 0x8AC8_1000_u32 as i32;
/// No result yet, which titles poll for.
pub(crate) const PENDING_RESULTS: HRESULT = 0x8AC8_1001_u32 as i32;
const INVALID_COMMAND: HRESULT = 0x8AC8_1002_u32 as i32;
const INVALID_STREAM: HRESULT = 0x8AC8_1003_u32 as i32;
const ALREADY_ACTIVE: HRESULT = 0x8AC8_1005_u32 as i32;
const BAD_PACKET: HRESULT = 0x8AC8_1008_u32 as i32;

/// Processing kinds; only plain decoding is implemented.
const DECODE_OPUS: u32 = 1;

const ACTIVATE: u32 = 1;
const DEACTIVATE: u32 = 2;
const PROCESS: u32 = 3;
const NOTIFY: u32 = 4;
const RESET: u32 = 5;

/// Command option: signal the connection's event when the result is ready.
const SIGNAL: u32 = 1;
/// Connect options.
const DEINTERLEAVED_OUTPUT: u32 = 4;
const RESULT_EVENT: u32 = 8;

/// The longest Opus packet duration at 48 kHz (120 ms).
const MAX_FRAMES: usize = 5760;

#[repr(C)]
pub struct ConnectInput {
    process: u32,
    streams: u32,
    commands_per_stream: u32,
    memory: u32,
    frames_per_output: u32,
    options: u32,
}

#[repr(C)]
pub struct ConnectOutput {
    memory: *mut c_void,
    result_event: HANDLE,
}

/// What every command starts with, and what its result echoes.
#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct CommandId {
    kind: u32,
    stream: u32,
    sequence: u32,
    options: u32,
    context: u64,
}

#[repr(C, packed)]
struct Activate {
    id: CommandId,
    channels: u32,
    init_length: u32,
    init: *const c_void,
    start_pitch: f32,
    processing_length: u32,
    processing: *mut c_void,
}

#[repr(C, packed)]
#[derive(Clone, Copy)]
struct Process {
    id: CommandId,
    pitch_ramp: f32,
    target_pitch: f32,
    first_frame: u32,
    frame_count: u32,
    input_length: u32,
    input: *const u8,
    output_length: u32,
    output: *mut u8,
}

#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct ApuResult {
    id: CommandId,
    state: u32,
    state_data: u64,
    usec: u64,
    error: HRESULT,
    frames: u32,
    output_length: u32,
    output: *mut u8,
    pitch: f32,
    input_length: u32,
    input: *const u8,
}

// SAFETY: the raw pointers are title addresses carried through, never
// dereferenced after the result is made.
unsafe impl Send for ApuResult {}

pub struct Connection {
    memory: *mut u8,
    layout: Layout,
    per_stream: u32,
    /// Commands run on the decoder threads ([`asynchronous`]).
    asynchronous: bool,
    shared: Arc<Shared>,
    state: Mutex<State>,
}

/// What a command needs where it runs, on the title's thread or a decoder
/// thread ([`run`]).
struct Shared {
    /// The connection's result event (a handle as a number), or 0.
    event: usize,
    options: u32,
    streams: Vec<Mutex<Option<OpusDecoder>>>,
    /// Decoders of deactivated streams, reset and handed to the next
    /// activation of their channel count (a decoder is tens of KB of tables
    /// and buffers; titles activate a stream per sound played).
    spare: Mutex<Vec<OpusDecoder>>,
    /// Commands queued and not yet run: a disconnect waits for them.
    in_flight: AtomicU32,
    /// Results of signalling commands done and not yet dequeued.
    owed: AtomicU32,
}

struct State {
    /// Results not yet dequeued, per stream.
    queued: Vec<u32>,
    results: VecDeque<Arc<Slot>>,
    commands: u32,
    dequeued: u32,
}

/// One command's result, filled where the command runs.
struct Slot {
    signal: bool,
    done: AtomicBool,
    result: Mutex<ApuResult>,
}

impl Slot {
    fn is_done(&self) -> bool {
        self.done.load(Ordering::Acquire)
    }
}

enum Command {
    Activate { channels: u32 },
    Deactivate,
    Reset,
    Notify,
    Process(Process),
}

struct Job {
    shared: Arc<Shared>,
    stream: usize,
    signal: bool,
    /// On a decoder thread: a done command wakes a title that waits on the
    /// event while signalled results are owed.
    wake_owed: bool,
    command: Command,
    slot: Arc<Slot>,
    /// When it was queued (`LARP_AUDIO_TIMING=1`, `super::audiotime`).
    sent: Option<std::time::Instant>,
}

// SAFETY: `Process` carries title addresses in the connection's memory,
// which lives until the disconnect has waited for `in_flight` to reach 0.
unsafe impl Send for Job {}

/// `LARP_AUDIO_ASYNC=1` (off by default): Opus packets are decoded on the
/// layer's own threads at the highest priority ([`workers`]) and the DSP's
/// convolutions too (`super::dsp`), not on the title's audio thread that
/// queues them, against crackles when that thread is late (frame pacing,
/// streaming spikes). Off, every command runs where it is queued, as before.
pub(crate) fn asynchronous() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = !cfg!(test) && std::env::var("LARP_AUDIO_ASYNC").is_ok_and(|v| v.trim() == "1");
        tracing::info!(on, "audio: Opus decoding and DSP convolutions on the layer's own threads (LARP_AUDIO_ASYNC=1)");
        on
    })
}

/// Threads for `cpus` logical processors: one for each `per`, from 1 to `most`.
pub(crate) fn threads_for(cpus: usize, per: usize, most: usize) -> usize {
    (cpus / per.max(1)).clamp(1, most.max(1))
}

/// The decoder threads, each with its own queue; a stream's commands all go
/// to one ([`XApuEnqueueCommand`]), so they run in their order.
fn workers() -> &'static [Mutex<Sender<Job>>] {
    static WORKERS: OnceLock<Vec<Mutex<Sender<Job>>>> = OnceLock::new();
    WORKERS.get_or_init(|| {
        let count = threads_for(super::audiotime::logical(), 4, 4);
        (0..count)
            .filter_map(|i| {
                let (tx, rx) = channel::<Job>();
                let spawned = std::thread::Builder::new().name(format!("larp-apu-{i}")).spawn(move || {
                    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST};
                    // SAFETY: this thread's own pseudo handle.
                    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) };
                    while let Ok(job) = rx.recv() {
                        run(job);
                    }
                });
                match spawned {
                    Ok(_) => Some(Mutex::new(tx)),
                    Err(e) => {
                        tracing::warn!(error = %e, "audio decoder: a thread not started");
                        None
                    }
                }
            })
            .collect()
    })
}

thread_local! {
    /// The decoded frames of the packet at hand, kept between commands.
    static PCM: RefCell<Vec<f32>> = const { RefCell::new(Vec::new()) };
}

/// Runs one command and publishes its result: the slot is done, the event
/// set for a signalling command (or, on a decoder thread, while signalled
/// results are owed). A command that panics deactivates its stream.
fn run(job: Job) {
    let Job { shared, stream, signal, wake_owed, command, slot, sent } = job;
    let start = std::time::Instant::now();
    let before = *slot.result.lock().unwrap_or_else(|e| e.into_inner());
    let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| execute(&shared, stream, command, before)));
    let result = ran.unwrap_or_else(|_| {
        tracing::error!(stream, "audio decoder: a command panicked; its stream is deactivated");
        *shared.streams[stream].lock().unwrap_or_else(|e| e.into_inner()) = None;
        ApuResult { error: E_FAIL, ..before }
    });
    *slot.result.lock().unwrap_or_else(|e| e.into_inner()) = result;
    if signal {
        shared.owed.fetch_add(1, Ordering::AcqRel);
    }
    slot.done.store(true, Ordering::Release);
    if shared.event != 0 && (signal || (wake_owed && shared.owed.load(Ordering::Acquire) != 0)) {
        // SAFETY: our event, closed only once `in_flight` is 0.
        unsafe { SetEvent(shared.event as HANDLE) };
    }
    shared.in_flight.fetch_sub(1, Ordering::AcqRel);
    let path = if wake_owed { super::audiotime::Path::OpusThread } else { super::audiotime::Path::Opus };
    super::audiotime::record(path, sent, start);
}

fn execute(shared: &Shared, stream: usize, command: Command, before: ApuResult) -> ApuResult {
    let mut result = before;
    let mut decoder = shared.streams[stream].lock().unwrap_or_else(|e| e.into_inner());
    match command {
        Command::Activate { channels } => {
            tracing::trace!(stream, channels, "Opus stream: activated");
            result.error = if decoder.is_some() {
                ALREADY_ACTIVE
            } else {
                // A spare decoder of the channel count, reset: what `new` makes.
                let spare = {
                    let mut spare = shared.spare.lock().unwrap_or_else(|e| e.into_inner());
                    let at = spare.iter().rposition(|d| d.channels() == channels as usize);
                    at.map(|at| spare.swap_remove(at))
                };
                let made = match spare {
                    Some(mut d) => d.reset_state().map(|()| d),
                    None => OpusDecoder::new(48_000, channels as usize),
                };
                match made {
                    Ok(d) if (1..=2).contains(&channels) => {
                        *decoder = Some(d);
                        S_OK
                    }
                    _ => {
                        odd("Opus stream: activation refused", stream, format_args!("channels={channels}"));
                        E_INVALIDARG
                    }
                }
            };
        }
        Command::Deactivate => {
            if let Some(d) = decoder.take() {
                shared.spare.lock().unwrap_or_else(|e| e.into_inner()).push(d);
            }
        }
        Command::Reset => {
            if let Some(d) = decoder.as_mut() {
                let _ = d.reset_state();
            }
        }
        Command::Notify => {}
        Command::Process(command) => match decoder.as_mut() {
            Some(d) => PCM.with_borrow_mut(|pcm| process(d, pcm, shared.options, &command, &mut result)),
            None => {
                odd("Opus stream: packet for a stream not active", stream, format_args!(""));
                result.error = INVALID_STREAM;
            }
        },
    }
    result
}

fn lock(c: &Connection) -> std::sync::MutexGuard<'_, State> {
    c.state.lock().unwrap_or_else(|e| e.into_inner())
}

pub extern "system" fn XApuConnect(
    input: *const ConnectInput,
    output: *mut ConnectOutput,
    handle: *mut *mut Connection,
) -> HRESULT {
    if input.is_null() || output.is_null() || handle.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: checked non-null.
    let input = unsafe { &*input };
    if !(1..=500).contains(&input.streams)
        || !(1..=16).contains(&input.commands_per_stream)
        || input.memory == 0
    {
        return E_INVALIDARG;
    }
    if input.process != DECODE_OPUS {
        // shortcut: rate conversion (decode-convert, PCM convert) is not
        // implemented; add a resampler if a title connects for it.
        tracing::warn!(
            process = input.process,
            "audio decoder: processing kind not implemented"
        );
        return E_NOTIMPL;
    }
    if input.frames_per_output != 0 {
        return E_INVALIDARG;
    }
    let Ok(layout) = Layout::from_size_align(input.memory as usize, 16) else {
        return E_INVALIDARG;
    };
    // SAFETY: non-zero size.
    let memory = unsafe { std::alloc::alloc_zeroed(layout) };
    if memory.is_null() {
        return E_OUTOFMEMORY;
    }
    let event = if input.options & RESULT_EVENT != 0 {
        // SAFETY: plain auto-reset event, no name.
        unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) }
    } else {
        std::ptr::null_mut()
    };
    let streams = input.streams as usize;
    tracing::debug!(
        streams,
        memory = input.memory,
        options = input.options,
        "audio decoder: connected"
    );
    let connection = Box::new(Connection {
        memory,
        layout,
        per_stream: input.commands_per_stream,
        asynchronous: asynchronous() && !workers().is_empty(),
        shared: Arc::new(Shared {
            event: event as usize,
            options: input.options,
            streams: (0..streams).map(|_| Mutex::new(None)).collect(),
            spare: Mutex::new(Vec::new()),
            in_flight: AtomicU32::new(0),
            owed: AtomicU32::new(0),
        }),
        state: Mutex::new(State {
            queued: vec![0; streams],
            results: VecDeque::new(),
            commands: 0,
            dequeued: 0,
        }),
    });
    // SAFETY: checked non-null.
    unsafe {
        output.write(ConnectOutput {
            memory: memory.cast(),
            result_event: event,
        });
        handle.write(Box::into_raw(connection));
    }
    S_OK
}

pub extern "system" fn XApuDisconnect(handle: *mut Connection) -> HRESULT {
    if handle.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: made by `XApuConnect`; disconnected once.
    let connection = unsafe { Box::from_raw(handle) };
    // Commands still running read and write the connection's memory.
    super::dsp::wait_until_none(&connection.shared.in_flight, "audio decoder: disconnect");
    if connection.shared.event != 0 {
        // SAFETY: our event.
        unsafe { CloseHandle(connection.shared.event as HANDLE) };
    }
    // SAFETY: allocated in `XApuConnect` with this layout.
    unsafe { std::alloc::dealloc(connection.memory, connection.layout) };
    S_OK
}

pub extern "system" fn XApuEnqueueCommand(
    handle: *mut Connection,
    command: *const CommandId,
    total: *mut u32,
) -> HRESULT {
    if handle.is_null() || command.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: a connection from `XApuConnect`; every command starts with an id.
    let (connection, id) = unsafe { (&*handle, command.read_unaligned()) };
    let stream = id.stream as usize;
    if stream >= connection.shared.streams.len() {
        return INVALID_STREAM;
    }
    let parsed = match id.kind {
        // SAFETY: an activate command is this struct.
        ACTIVATE => Command::Activate { channels: unsafe { command.cast::<Activate>().read_unaligned() }.channels },
        DEACTIVATE => Command::Deactivate,
        RESET => Command::Reset,
        NOTIFY => Command::Notify,
        // SAFETY: a process command is this struct (copied: the title may
        // reuse its command once this returns).
        PROCESS => Command::Process(unsafe { command.cast::<Process>().read_unaligned() }),
        _ => return INVALID_COMMAND,
    };
    let signal = id.options & SIGNAL != 0;
    let slot = Arc::new(Slot {
        signal,
        done: AtomicBool::new(false),
        result: Mutex::new(ApuResult {
            id,
            state: 0,
            state_data: 0,
            usec: 0,
            error: S_OK,
            frames: 0,
            output_length: 0,
            output: std::ptr::null_mut(),
            pitch: 1.0,
            input_length: 0,
            input: std::ptr::null(),
        }),
    });
    let job = Job {
        shared: Arc::clone(&connection.shared),
        stream,
        signal,
        wake_owed: connection.asynchronous,
        command: parsed,
        slot: Arc::clone(&slot),
        sent: super::audiotime::stamp(),
    };
    let mut state = lock(connection);
    if state.queued[stream] >= connection.per_stream {
        return QUEUE_FULL;
    }
    state.queued[stream] += 1;
    state.commands = state.commands.wrapping_add(1);
    state.results.push_back(slot);
    if !total.is_null() {
        // SAFETY: optional out parameter.
        unsafe { total.write(state.commands) };
    }
    connection.shared.in_flight.fetch_add(1, Ordering::AcqRel);
    if connection.asynchronous {
        drop(state);
        let workers = workers();
        let sent = workers[stream % workers.len()].lock().unwrap_or_else(|e| e.into_inner()).send(job);
        if let Err(back) = sent {
            // The thread is gone: run it here.
            run(back.0);
        }
    } else {
        // Run under the connection's lock, as before: commands queued from
        // several threads run in the order of their results.
        run(job);
    }
    S_OK
}

/// Decodes one packet into the command's output buffer, keeping the frames
/// from `first_frame` on, at most `frame_count` of them; `pcm` is the
/// connection's room for the decoded frames.
fn process(decoder: &mut OpusDecoder, pcm: &mut Vec<f32>, options: u32, command: &Process, result: &mut ApuResult) {
    let channels = decoder.channels();
    let (input, input_length) = (command.input, command.input_length);
    let (output, output_length) = (command.output, command.output_length);
    result.input = input;
    result.input_length = input_length;
    result.output = output;
    if input.is_null() || output.is_null() || input_length == 0 {
        result.error = E_INVALIDARG;
        return;
    }
    // SAFETY: the title's packet in its connection memory.
    let packet = unsafe { std::slice::from_raw_parts(input, input_length as usize) };
    if pcm.len() < MAX_FRAMES * channels {
        pcm.resize(MAX_FRAMES * channels, 0.0);
    }
    let pcm = &mut pcm[..MAX_FRAMES * channels];
    let decoded = match decoder.decode(packet, MAX_FRAMES, pcm) {
        Ok(n) => n,
        Err(e) => {
            odd("Opus stream: packet did not decode", command.id.stream as usize, format_args!("bytes={input_length} {e:?}"));
            result.error = BAD_PACKET;
            return;
        }
    };
    let first = (command.first_frame as usize).min(decoded);
    let frames = (decoded - first)
        .min(command.frame_count as usize)
        .min(output_length as usize / (4 * channels));
    let kept = &pcm[first * channels..(first + frames) * channels];
    // The title's output buffer need not be 4-byte aligned: written a float
    // at a time, unaligned, not as a slice of floats (which must be).
    // SAFETY: `frames` is capped by the output's byte length.
    let write = |at: usize, value: f32| unsafe { output.add(at * 4).cast::<[u8; 4]>().write_unaligned(value.to_le_bytes()) };
    if options & DEINTERLEAVED_OUTPUT != 0 && channels == 2 {
        for (i, frame) in kept.as_chunks::<2>().0.iter().enumerate() {
            write(i, frame[0]);
            write(frames + i, frame[1]);
        }
    } else {
        // SAFETY: the decoded frames and the title's buffer are apart, and it
        // has room for them.
        unsafe { std::ptr::copy_nonoverlapping(kept.as_ptr().cast::<u8>(), output, kept.len() * 4) };
    }
    result.frames = frames as u32;
    result.output_length = (frames * channels * 4) as u32;
    if frames == 0 {
        odd(
            "Opus stream: packet gave no frames",
            command.id.stream as usize,
            format_args!(
                "decoded={decoded} first_frame={} frame_count={} output_bytes={output_length}",
                { command.first_frame },
                { command.frame_count }
            ),
        );
    }
}

/// TEMPORARY (phone audio): the first few of each kind of Opus command that gives the title no
/// sound, which the title is otherwise told only by a result's error or length.
fn odd(what: &'static str, stream: usize, detail: std::fmt::Arguments) {
    static SAID: Mutex<Vec<(&'static str, u32)>> = Mutex::new(Vec::new());
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    let count = match said.iter_mut().find(|(w, _)| *w == what) {
        Some((_, n)) => n,
        None => {
            said.push((what, 0));
            &mut said.last_mut().expect("pushed").1
        }
    };
    *count += 1;
    if *count <= 20 || count.is_power_of_two() {
        tracing::debug!(stream, count = *count, "{what}: {detail}");
    }
}

pub extern "system" fn XApuDequeueResult(handle: *mut Connection, out: *mut ApuResult) -> HRESULT {
    if handle.is_null() || out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: a connection from `XApuConnect`.
    let connection = unsafe { &*handle };
    let mut state = lock(connection);
    // In the order of commands: one still running holds back those after it.
    if !state.results.front().is_some_and(|s| s.is_done()) {
        return PENDING_RESULTS;
    }
    let Some(slot) = state.results.pop_front() else {
        return PENDING_RESULTS;
    };
    if slot.signal {
        connection.shared.owed.fetch_sub(1, Ordering::AcqRel);
    }
    let result = *slot.result.lock().unwrap_or_else(|e| e.into_inner());
    let stream = result.id.stream as usize;
    state.queued[stream] -= 1;
    state.dequeued = state.dequeued.wrapping_add(1);
    // SAFETY: the title passes room for one result.
    unsafe { out.write_unaligned(result) };
    S_OK
}

pub extern "system" fn XApuGetResultCount(handle: *mut Connection, total: *mut u32) -> u32 {
    if handle.is_null() {
        return 0;
    }
    // SAFETY: a connection from `XApuConnect`.
    let state = lock(unsafe { &*handle });
    if !total.is_null() {
        // SAFETY: optional out parameter.
        unsafe { total.write(state.dequeued) };
    }
    state.results.iter().take_while(|s| s.is_done()).count() as u32
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "apu",
        dlls: &["xapu.dll"],
        exports: vec![
            hle_export!(XApuConnect),
            hle_export!(XApuDisconnect),
            hle_export!(XApuEnqueueCommand),
            hle_export!(XApuDequeueResult),
            hle_export!(XApuGetResultCount),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn threads_follow_the_processors_within_bounds() {
        assert_eq!(threads_for(1, 4, 4), 1);
        assert_eq!(threads_for(8, 4, 4), 2);
        assert_eq!(threads_for(32, 4, 4), 4);
        assert_eq!(threads_for(16, 8, 2), 2);
        assert_eq!(threads_for(4, 8, 2), 1);
    }

    /// Where it is queued (`LARP_AUDIO_ASYNC` is off in tests): a command's
    /// result is ready at once and dequeued in the order of commands.
    #[test]
    fn a_command_queued_is_dequeued_at_once() {
        let input = ConnectInput { process: DECODE_OPUS, streams: 2, commands_per_stream: 2, memory: 4096, frames_per_output: 0, options: 0 };
        let mut output = ConnectOutput { memory: std::ptr::null_mut(), result_event: std::ptr::null_mut() };
        let mut handle = std::ptr::null_mut();
        assert_eq!(XApuConnect(&input, &mut output, &mut handle), S_OK);
        let notify = |stream: u32, sequence: u32| CommandId { kind: NOTIFY, stream, sequence, options: 0, context: 0 };
        let mut total = 0;
        assert_eq!(XApuEnqueueCommand(handle, &notify(1, 7), &mut total), S_OK);
        assert_eq!(XApuEnqueueCommand(handle, &notify(0, 8), &mut total), S_OK);
        assert_eq!(total, 2);
        assert_eq!(XApuEnqueueCommand(handle, &notify(1, 9), &mut total), S_OK);
        assert_eq!(XApuEnqueueCommand(handle, &notify(1, 10), &mut total), QUEUE_FULL);
        assert_eq!(XApuEnqueueCommand(handle, &notify(2, 11), &mut total), INVALID_STREAM);
        assert_eq!(XApuGetResultCount(handle, std::ptr::null_mut()), 3);
        // SAFETY: a plain result, written by the call.
        let mut result: ApuResult = unsafe { std::mem::zeroed() };
        for sequence in [7, 8, 9] {
            assert_eq!(XApuDequeueResult(handle, &mut result), S_OK);
            assert_eq!({ result.id.sequence }, sequence);
            assert_eq!({ result.error }, S_OK);
        }
        assert_eq!(XApuDequeueResult(handle, &mut result), PENDING_RESULTS);
        assert_eq!(XApuDisconnect(handle), S_OK);
    }
}
