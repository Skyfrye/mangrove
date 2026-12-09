//! Discrete choice stepping for numeric rows on the title's Settings screen
//! Graphics tab (`i32`, `u32`, and `f32` rows).
//!
//! Without this module, numeric rows whose metadata gives a coarse range or no
//! step size step by 1 (e.g. `30 -> 31 -> 32` for `frame_rate` whose choices
//! are `30 / 40 / 60`, or `1 -> 2 -> 3` for `ssro_sample_count` whose choices
//! are `1 / 2 / 4 / 8`), and non-choice values are dropped on exit.
//!
//! Each numeric row type in `settings_menu_make_row` uses one dedicated vtable
//! pair in `.rdata`:
//!
//! * primary vtable slot 7 (`Bind(row)`): reads `Min` (`+0x6C`), `Max`
//!   (`+0x70`), and `Step` (`+0x74`) from metadata, reads the field from the
//!   screen's settings block into `Value` (`+0x68`), and writes `RangePos`
//!   (`+0x78`) and `RangeSize` (`+0x7C`).
//! * data-binding interface at `row + 0x60`, vtable slot 1
//!   (`OnValueChanged(iface60)`): writes `[row + 0x68]` back to the field at
//!   `[row + 0x50]` and calls `notify_changed` (`title+0x23A3420`).
//!
//! We patch those six single-use vtable slots (only when every slot and the
//! notifier prologue match the expected build) and restrict our behavior to
//! rows whose field lies in [`super::gfxtab::PARTS`]:
//!
//! * After `Bind`: clamp `Min`/`Max` to the option's choices and set `Step` to
//!   the smallest positive gap between choices (giving uniform-step rows exact
//!   native stepping).
//! * On `OnValueChanged`: snap any non-choice stepped value directionally to
//!   the next choice (`old < raw` -> next higher choice, `raw < old` -> next
//!   lower choice), write the snapped value directly to `[row + 0x50]` while
//!   leaving `[row + 0x68]` at `raw`, and call `notify_changed`. The row's
//!   `Refresh` then sees `[row + 0x68] != *instance` (in `0x140388560` /
//!   `0x140387AF0`), updates `[row + 0x68]` to the snapped value, and notifies
//!   the UI widget immediately.
//!
//! Controlled by `LARP_GRAPHICS_STEPPERS` (on by default; `=0` disables).

use std::sync::atomic::{AtomicUsize, Ordering};

use larp_game::settings::{Choice, Kind, SETTINGS, Setting, Target};

use super::titlemenu;

/// Vtable slots and expected targets for build `b99f876b74...`.
const I32_BIND_SLOT: usize = 0x61C_ACD8;
const I32_BIND_ORIG: usize = 0x23A_4B80;
const I32_CHANGED_SLOT: usize = 0x61C_ACF8;
const I32_CHANGED_ORIG: usize = 0x23A_4AD0;

const U32_BIND_SLOT: usize = 0x61C_AD98;
const U32_BIND_ORIG: usize = 0x23A_4410;
const U32_CHANGED_SLOT: usize = 0x61C_ADB8;
const U32_CHANGED_ORIG: usize = 0x23A_4360;

const F32_BIND_SLOT: usize = 0x61C_AE58;
const F32_BIND_ORIG: usize = 0x23A_3CF0;
const F32_CHANGED_SLOT: usize = 0x61C_AE78;
const F32_CHANGED_ORIG: usize = 0x23A_3C40;

/// `settings_row_notify_changed(instance_ptr)` (`0x1423A3420`).
const NOTIFY_CHANGED: usize = 0x23A_3420;
const NOTIFY_PROLOGUE: [u8; 6] = [0x56, 0x57, 0x48, 0x83, 0xEC, 0x48];

/// Row object field offsets shared by `i32`, `u32`, and `f32` rows.
const ROW_MEMBER: usize = 0x40;
const ROW_INSTANCE: usize = 0x50;
const ROW_IFACE60: usize = 0x60;
const ROW_VALUE: usize = 0x68;
const ROW_MIN: usize = 0x6C;
const ROW_MAX: usize = 0x70;
const ROW_STEP: usize = 0x74;
const ROW_RANGE_POS: usize = 0x78;
const ROW_RANGE_SIZE: usize = 0x7C;

const EPS: f64 = 1e-4;

static ORIG_I32_BIND: AtomicUsize = AtomicUsize::new(0);
static ORIG_I32_CHANGED: AtomicUsize = AtomicUsize::new(0);
static ORIG_U32_BIND: AtomicUsize = AtomicUsize::new(0);
static ORIG_U32_CHANGED: AtomicUsize = AtomicUsize::new(0);
static ORIG_F32_BIND: AtomicUsize = AtomicUsize::new(0);
static ORIG_F32_CHANGED: AtomicUsize = AtomicUsize::new(0);
static NOTIFY_FN: AtomicUsize = AtomicUsize::new(0);

/// Whether graphics tab number steppers snap to option choices
/// (`LARP_GRAPHICS_STEPPERS`, on unless `0`).
pub fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_GRAPHICS_STEPPERS").map_or(true, |v| v != "0"))
}

/// Computes `(min, max, step)` for an ascending slice of choices, where `step`
/// is the smallest positive gap between consecutive choices.
pub fn bounds_and_step(choices: &[Choice]) -> Option<(f64, f64, f64)> {
    if choices.len() < 2 {
        return None;
    }
    let min = choices.first()?.value;
    let max = choices.last()?.value;
    if !(max > min) {
        return None;
    }
    let mut step = f64::INFINITY;
    for w in choices.windows(2) {
        let d = w[1].value - w[0].value;
        if d > EPS && d < step {
            step = d;
        }
    }
    step.is_finite().then_some((min, max, step))
}

/// Directionally snaps a stepped value `raw` (moved from `old`) onto one of
/// `choices` (assumed sorted ascending):
///
/// * If `raw` already matches a choice within `1e-4`, returns that choice.
/// * If `raw > old`: returns the smallest choice strictly greater than `old`
///   (clamped to the last choice).
/// * If `raw < old`: returns the largest choice strictly less than `old`
///   (clamped to the first choice).
/// * Otherwise returns the nearest choice to `raw`.
pub fn step_choice(choices: &[Choice], old: f64, raw: f64) -> f64 {
    if choices.is_empty() {
        return raw;
    }
    if let Some(exact) = choices.iter().find(|c| (c.value - raw).abs() <= EPS) {
        return exact.value;
    }
    if raw > old + EPS {
        choices.iter().find(|c| c.value > old + EPS).unwrap_or(&choices[choices.len() - 1]).value
    } else if raw < old - EPS {
        choices.iter().rev().find(|c| c.value < old - EPS).unwrap_or(&choices[0]).value
    } else {
        choices
            .iter()
            .min_by(|a, b| (a.value - raw).abs().total_cmp(&(b.value - raw).abs()))
            .map_or(raw, |c| c.value)
    }
}

/// Installs the six vtable hooks for `i32`, `u32`, and `f32` Settings screen
/// rows, after verifying every slot and the notifier prologue match `base`.
///
/// # Safety
/// `base` must be the mapped title image before title UI code runs.
pub unsafe fn install(base: usize) {
    if !enabled() || base == 0 {
        return;
    }
    use windows_sys::Win32::System::Memory::{PAGE_READWRITE, VirtualProtect};

    let notify = base + NOTIFY_CHANGED;
    if !titlemenu::readable(notify, NOTIFY_PROLOGUE.len()) {
        println!("steppers       notifier not readable at title+{NOTIFY_CHANGED:#x}: not installed");
        return;
    }
    // SAFETY: checked readable above.
    let prologue = unsafe { std::slice::from_raw_parts(notify as *const u8, NOTIFY_PROLOGUE.len()) };
    if prologue != NOTIFY_PROLOGUE {
        println!("steppers       notifier prologue mismatch at title+{NOTIFY_CHANGED:#x}: not installed");
        return;
    }

    let hooks: [(&str, usize, usize, &AtomicUsize, usize); 6] = [
        ("i32 bind", I32_BIND_SLOT, I32_BIND_ORIG, &ORIG_I32_BIND, hooked_i32_bind as *const () as usize),
        ("i32 changed", I32_CHANGED_SLOT, I32_CHANGED_ORIG, &ORIG_I32_CHANGED, hooked_i32_changed as *const () as usize),
        ("u32 bind", U32_BIND_SLOT, U32_BIND_ORIG, &ORIG_U32_BIND, hooked_u32_bind as *const () as usize),
        ("u32 changed", U32_CHANGED_SLOT, U32_CHANGED_ORIG, &ORIG_U32_CHANGED, hooked_u32_changed as *const () as usize),
        ("f32 bind", F32_BIND_SLOT, F32_BIND_ORIG, &ORIG_F32_BIND, hooked_f32_bind as *const () as usize),
        ("f32 changed", F32_CHANGED_SLOT, F32_CHANGED_ORIG, &ORIG_F32_CHANGED, hooked_f32_changed as *const () as usize),
    ];

    // Verify all six vtable slots before modifying any of them.
    for &(name, slot_off, orig_off, ..) in &hooks {
        let slot = base + slot_off;
        if !titlemenu::readable(slot, 8) {
            println!("steppers       vtable slot {name} not readable: not installed");
            return;
        }
        // SAFETY: checked readable above.
        let cur = unsafe { (slot as *const usize).read() };
        if cur != base + orig_off {
            println!("steppers       vtable slot {name} mismatch ({cur:#x} != {:#x}): not installed", base + orig_off);
            return;
        }
    }

    NOTIFY_FN.store(notify, Ordering::Release);
    let mut patched = 0usize;
    for &(name, slot_off, orig_off, store, replacement) in &hooks {
        let slot = base + slot_off;
        store.store(base + orig_off, Ordering::Release);
        let mut old = 0u32;
        // SAFETY: vtable slot verified above; temporarily made writable for one pointer write.
        unsafe {
            if VirtualProtect(slot as *const _, 8, PAGE_READWRITE, &mut old) == 0 {
                println!("steppers       VirtualProtect failed for {name}");
                continue;
            }
            (slot as *mut usize).write_volatile(replacement);
            VirtualProtect(slot as *const _, 8, old, &mut old);
        }
        patched += 1;
    }
    println!("steppers       graphics tab number steppers active ({patched}/6 vtable hooks)");
}

fn setting_for_row(row: usize, expected_kind: Kind) -> Option<(&'static Setting, usize)> {
    let member = titlemenu::qword(row + ROW_MEMBER);
    let instance = titlemenu::qword(row + ROW_INSTANCE);
    let (_, at) = titlemenu::field_of(member, instance)?;
    let setting = SETTINGS
        .iter()
        .find(|s| matches!(s.target, Target::Field { at: a, kind } if a == at && kind == expected_kind))?;
    Some((setting, instance))
}

unsafe fn notify_changed(instance: usize) {
    let f = NOTIFY_FN.load(Ordering::Acquire);
    if f == 0 {
        return;
    }
    // SAFETY: verified title+0x23A3420 (`void notify_changed(void *instance)`).
    let notify: extern "system" fn(usize) = unsafe { std::mem::transmute(f) };
    notify(instance);
}

extern "system" fn hooked_i32_bind(row: usize) {
    let orig = ORIG_I32_BIND.load(Ordering::Acquire);
    if orig != 0 {
        // SAFETY: original i32 row Bind method.
        let f: extern "system" fn(usize) = unsafe { std::mem::transmute(orig) };
        f(row);
    }
    let Some((setting, _)) = setting_for_row(row, Kind::I32) else { return };
    let Some((min, max, step)) = bounds_and_step(setting.choices) else { return };
    if !titlemenu::readable(row + ROW_VALUE, 0x18) {
        return;
    }
    let (min_i, max_i, step_i) = (min.round() as i32, max.round() as i32, (step.round() as i32).max(1));
    // SAFETY: row + 0x68..0x80 is the i32 row's bound value/min/max/step/range fields.
    unsafe {
        let val = ((row + ROW_VALUE) as *const i32).read_unaligned();
        ((row + ROW_MIN) as *mut i32).write_unaligned(min_i);
        ((row + ROW_MAX) as *mut i32).write_unaligned(max_i);
        ((row + ROW_STEP) as *mut i32).write_unaligned(step_i);
        ((row + ROW_RANGE_POS) as *mut i32).write_unaligned(val.saturating_sub(min_i));
        ((row + ROW_RANGE_SIZE) as *mut i32).write_unaligned(val.max(max_i).saturating_sub(min_i));
    }
}

extern "system" fn hooked_u32_bind(row: usize) {
    let orig = ORIG_U32_BIND.load(Ordering::Acquire);
    if orig != 0 {
        // SAFETY: original u32 row Bind method.
        let f: extern "system" fn(usize) = unsafe { std::mem::transmute(orig) };
        f(row);
    }
    let Some((setting, _)) = setting_for_row(row, Kind::U32) else { return };
    let Some((min, max, step)) = bounds_and_step(setting.choices) else { return };
    if !titlemenu::readable(row + ROW_VALUE, 0x18) {
        return;
    }
    let (min_u, max_u, step_u) = (min.max(0.0).round() as u32, max.max(0.0).round() as u32, (step.round() as u32).max(1));
    // SAFETY: row + 0x68..0x80 is the u32 row's bound value/min/max/step/range fields.
    unsafe {
        let val = ((row + ROW_VALUE) as *const u32).read_unaligned();
        ((row + ROW_MIN) as *mut u32).write_unaligned(min_u);
        ((row + ROW_MAX) as *mut u32).write_unaligned(max_u);
        ((row + ROW_STEP) as *mut u32).write_unaligned(step_u);
        ((row + ROW_RANGE_POS) as *mut u32).write_unaligned(val.saturating_sub(min_u));
        ((row + ROW_RANGE_SIZE) as *mut u32).write_unaligned(val.max(max_u).saturating_sub(min_u));
    }
}

extern "system" fn hooked_f32_bind(row: usize) {
    let orig = ORIG_F32_BIND.load(Ordering::Acquire);
    if orig != 0 {
        // SAFETY: original f32 row Bind method.
        let f: extern "system" fn(usize) = unsafe { std::mem::transmute(orig) };
        f(row);
    }
    let Some((setting, _)) = setting_for_row(row, Kind::F32) else { return };
    let Some((min, max, step)) = bounds_and_step(setting.choices) else { return };
    if !titlemenu::readable(row + ROW_VALUE, 0x18) {
        return;
    }
    let (min_f, max_f, step_f) = (min as f32, max as f32, step as f32);
    // SAFETY: row + 0x68..0x80 is the f32 row's bound value/min/max/step/range fields.
    unsafe {
        let val = ((row + ROW_VALUE) as *const f32).read_unaligned();
        ((row + ROW_MIN) as *mut f32).write_unaligned(min_f);
        ((row + ROW_MAX) as *mut f32).write_unaligned(max_f);
        ((row + ROW_STEP) as *mut f32).write_unaligned(step_f);
        ((row + ROW_RANGE_POS) as *mut f32).write_unaligned(val - min_f);
        ((row + ROW_RANGE_SIZE) as *mut f32).write_unaligned(val.max(max_f) - min_f);
    }
}

extern "system" fn hooked_i32_changed(iface60: usize) {
    let orig = ORIG_I32_CHANGED.load(Ordering::Acquire);
    if let Some(row) = iface60.checked_sub(ROW_IFACE60)
        && let Some((setting, instance)) = setting_for_row(row, Kind::I32)
        && titlemenu::readable(row + ROW_VALUE, 4)
        && titlemenu::readable(instance, 4)
    {
        // SAFETY: row+0x68 and instance are checked readable i32 fields.
        let (old, raw) = unsafe {
            (((instance) as *const i32).read_unaligned(), ((row + ROW_VALUE) as *const i32).read_unaligned())
        };
        let snapped = step_choice(setting.choices, f64::from(old), f64::from(raw)).round() as i32;
        if snapped != raw {
            // Write snapped value directly into the screen's settings block while
            // leaving [row + 0x68] at `raw` so Refresh sees the difference and
            // fires the UI binding notification.
            // SAFETY: instance lies inside the screen's writable settings block.
            unsafe {
                (instance as *mut i32).write_unaligned(snapped);
                notify_changed(instance);
            }
            return;
        }
    }
    if orig != 0 {
        // SAFETY: original i32 OnValueChanged method.
        let f: extern "system" fn(usize) = unsafe { std::mem::transmute(orig) };
        f(iface60);
    }
}

extern "system" fn hooked_u32_changed(iface60: usize) {
    let orig = ORIG_U32_CHANGED.load(Ordering::Acquire);
    if let Some(row) = iface60.checked_sub(ROW_IFACE60)
        && let Some((setting, instance)) = setting_for_row(row, Kind::U32)
        && titlemenu::readable(row + ROW_VALUE, 4)
        && titlemenu::readable(instance, 4)
    {
        // SAFETY: row+0x68 and instance are checked readable u32 fields.
        let (old, raw) = unsafe {
            (((instance) as *const u32).read_unaligned(), ((row + ROW_VALUE) as *const u32).read_unaligned())
        };
        let snapped = step_choice(setting.choices, f64::from(old), f64::from(raw)).max(0.0).round() as u32;
        if snapped != raw {
            // SAFETY: instance lies inside the screen's writable settings block.
            unsafe {
                (instance as *mut u32).write_unaligned(snapped);
                notify_changed(instance);
            }
            return;
        }
    }
    if orig != 0 {
        // SAFETY: original u32 OnValueChanged method.
        let f: extern "system" fn(usize) = unsafe { std::mem::transmute(orig) };
        f(iface60);
    }
}

extern "system" fn hooked_f32_changed(iface60: usize) {
    let orig = ORIG_F32_CHANGED.load(Ordering::Acquire);
    if let Some(row) = iface60.checked_sub(ROW_IFACE60)
        && let Some((setting, instance)) = setting_for_row(row, Kind::F32)
        && titlemenu::readable(row + ROW_VALUE, 4)
        && titlemenu::readable(instance, 4)
    {
        // SAFETY: row+0x68 and instance are checked readable f32 fields.
        let (old, raw) = unsafe {
            (((instance) as *const f32).read_unaligned(), ((row + ROW_VALUE) as *const f32).read_unaligned())
        };
        let snapped = step_choice(setting.choices, f64::from(old), f64::from(raw)) as f32;
        if (snapped - raw).abs() > 1e-4 {
            // SAFETY: instance lies inside the screen's writable settings block.
            unsafe {
                (instance as *mut f32).write_unaligned(snapped);
                notify_changed(instance);
            }
            return;
        }
    }
    if orig != 0 {
        // SAFETY: original f32 OnValueChanged method.
        let f: extern "system" fn(usize) = unsafe { std::mem::transmute(orig) };
        f(iface60);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use larp_game::settings::TAB_LEFT_OUT;

    fn choices(vals: &[f64]) -> Vec<Choice> {
        vals.iter().map(|&value| Choice { text: "", value }).collect()
    }

    #[test]
    fn frame_rate_steps_30_40_60_both_ways() {
        let cs = choices(&[30.0, 40.0, 60.0]);
        assert_eq!(bounds_and_step(&cs), Some((30.0, 60.0, 10.0)));
        // Right from 30 -> 31 or 40 both land on 40.
        assert_eq!(step_choice(&cs, 30.0, 31.0), 40.0);
        assert_eq!(step_choice(&cs, 30.0, 40.0), 40.0);
        // Right from 40 -> 41 or 50 both jump to 60.
        assert_eq!(step_choice(&cs, 40.0, 41.0), 60.0);
        assert_eq!(step_choice(&cs, 40.0, 50.0), 60.0);
        // Right at max clamps to 60.
        assert_eq!(step_choice(&cs, 60.0, 70.0), 60.0);
        // Left from 60 -> 59 or 50 both jump back to 40.
        assert_eq!(step_choice(&cs, 60.0, 59.0), 40.0);
        assert_eq!(step_choice(&cs, 60.0, 50.0), 40.0);
        // Left from 40 -> 39 or 30 both land on 30.
        assert_eq!(step_choice(&cs, 40.0, 39.0), 30.0);
        assert_eq!(step_choice(&cs, 40.0, 30.0), 30.0);
        // Left at min clamps to 30.
        assert_eq!(step_choice(&cs, 30.0, 20.0), 30.0);
        // Out-of-range starting value 0 stepping right lands on 30.
        assert_eq!(step_choice(&cs, 0.0, 10.0), 30.0);
    }

    #[test]
    fn non_uniform_int_and_float_rows_snap_cleanly() {
        let ssro = choices(&[1.0, 2.0, 4.0, 8.0]);
        assert_eq!(bounds_and_step(&ssro), Some((1.0, 8.0, 1.0)));
        assert_eq!(step_choice(&ssro, 2.0, 3.0), 4.0);
        assert_eq!(step_choice(&ssro, 4.0, 5.0), 8.0);
        assert_eq!(step_choice(&ssro, 8.0, 7.0), 4.0);
        assert_eq!(step_choice(&ssro, 4.0, 3.0), 2.0);

        let lod = choices(&[0.25, 0.5, 0.75, 1.0, 1.5, 2.0, 4.0]);
        assert_eq!(bounds_and_step(&lod), Some((0.25, 4.0, 0.25)));
        assert_eq!(step_choice(&lod, 1.0, 1.25), 1.5);
        assert_eq!(step_choice(&lod, 2.0, 2.25), 4.0);
        assert_eq!(step_choice(&lod, 4.0, 3.75), 2.0);

        let bias = choices(&[-2.0, -1.0, -0.5, 0.0, 0.5, 1.0]);
        assert_eq!(bounds_and_step(&bias), Some((-2.0, 1.0, 0.5)));
        assert_eq!(step_choice(&bias, -2.0, -1.5), -1.0);
        assert_eq!(step_choice(&bias, -1.0, -1.5), -2.0);
    }

    #[test]
    fn every_shown_graphics_numeric_setting_has_valid_bounds_and_step() {
        for s in SETTINGS {
            if let Target::Field { at, kind } = s.target
                && at >= 0x460
                && !TAB_LEFT_OUT.contains(&at)
                && matches!(kind, Kind::I32 | Kind::U32 | Kind::F32)
            {
                let (min, max, step) = bounds_and_step(s.choices)
                    .unwrap_or_else(|| panic!("{} (+{at:#x}) lacks valid bounds/step", s.key));
                assert!(max > min && step > 0.0, "{} (+{at:#x})", s.key);
            }
        }
    }
}
