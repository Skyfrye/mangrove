// Ported from Ignition's Dialog.cs, (c) 2026 zro, MIT License (licenses/IGNITION-MIT.txt).
//! Mangrove's post-run questionnaire, in Dialog's look: smoothness 1-5, the picture problems as check boxes,
//! "did it freeze or crash" (pre-filled from how the run ended), an optional note, "Don't ask again", and
//! Skip / Send. The model is `ui_logic::questionnaire`; the answers go onto the session's history line.

use windows::Win32::Foundation::HWND;

use super::controls::Canvas;
use super::dialog::{Host, Modal, render, run_modal, scale_for, measure};
use super::gdip::Rect;
use super::kit::*;
use super::lang::t as tr;
use super::theme::th;
use crate::ui_logic::questionnaire::{self as q, Questionnaire};

const CLOSE: Wid = 1;
const STAR: Wid = 10; // 10..14
const PROB: Wid = 20; // 20..
const FROZE: Wid = 40;
const NOTE: Wid = 41;
const NEVER: Wid = 42;
const SKIP: Wid = 50;
const SEND: Wid = 51;

pub struct Survey {
    scene: Scene,
    q: Questionnaire,
    keys: Vec<&'static str>,
    w: i32,
    h: i32,
    k: f32,
    /// (text, rectangle) of the question lines the dialog draws itself.
    lines: Vec<(String, Rect)>,
    pub sent: bool,
}

impl Survey {
    pub fn new(k: f32, crashed: bool) -> Survey {
        let t = th();
        let s = |v: f32| sc(k, v);
        let mut scene = Scene::new(k, t.p().surface);
        let (left, right) = (header_text_left(k), s(44.0));
        let w = s(780.0);
        let cw = w - left - right;
        let mut y = header_height(k) + s(14.0);
        let mut lines = Vec::new();
        let qfont = t.pick("Text Regular", 11.25);
        let qh = measure(k, &qfont, "Ag", cw, ONE).1;
        let ask = |lines: &mut Vec<(String, Rect)>, y: &mut i32, text: &str| {
            lines.push((tr(text), Rect::new(left, *y, cw, qh)));
            *y += qh + s(8.0);
        };
        ask(&mut lines, &mut y, q::RATING_QUESTION);
        let bw = s(64.0);
        for i in 0..q::STARS as u32 {
            scene.pill(STAR + i, &(i + 1).to_string(), false, 11.0, Rect::new(left + i as i32 * (bw + s(10.0)), y, bw, s(44.0)));
        }
        y += s(44.0) + s(16.0);
        ask(&mut lines, &mut y, q::PROBLEMS_QUESTION);
        let probs = q::problems();
        let col = cw / 2;
        let mut keys = Vec::new();
        for (i, (key, label)) in probs.iter().enumerate() {
            let (cx, cy) = (left + (i as i32 % 2) * col, y + (i as i32 / 2) * s(30.0));
            let text = tr(label);
            scene.put(PROB + i as u32, || Kind::Check { text: text.clone(), checked: false, fade: super::anim::Fader::new(140.0) }, Rect::new(cx, cy, col - s(8.0), s(28.0)));
            keys.push(*key);
        }
        y += ((probs.len() as i32 + 1) / 2) * s(30.0) + s(10.0);
        let froze = tr(q::FROZE_QUESTION);
        scene.put(FROZE, || Kind::Check { text: froze.clone(), checked: crashed, fade: super::anim::Fader::new(140.0) }, Rect::new(left, y, cw, s(28.0)));
        scene.set_checked(FROZE, crashed, false);
        y += s(38.0);
        ask(&mut lines, &mut y, q::NOTE_QUESTION);
        scene.put(NOTE, || Kind::Edit(Edit { pt: 10.0, pill: false, ..Edit::default() }), Rect::new(left, y, cw, s(44.0)));
        y += s(44.0) + s(12.0);
        let never = tr(q::NEVER_TEXT);
        scene.put(NEVER, || Kind::Check { text: never.clone(), checked: false, fade: super::anim::Fader::new(140.0) }, Rect::new(left, y, cw, s(28.0)));
        y += s(28.0) + s(14.0);
        let (bh, bw2) = (s(54.0), s(170.0));
        scene.pill(SEND, &tr("Send"), true, 11.0, Rect::new(w - right - bw2, y, bw2, bh));
        scene.pill_jump(SEND, true);
        scene.pill(SKIP, &tr("Skip"), false, 11.0, Rect::new(w - right - 2 * bw2 - s(16.0), y, bw2, bh));
        scene.put(CLOSE, || Kind::Close, close_rect(w, k));
        scene.focus_id(SEND);
        let h = y + bh + s(36.0);
        Survey { scene, q: Questionnaire::new(crashed), keys, w, h, k, lines, sent: false }
    }

    pub fn questionnaire(&self) -> &Questionnaire {
        &self.q
    }

    fn stars(&self) -> Option<u8> {
        (0..q::STARS as u32).rev().find(|i| self.scene.ws.iter().any(|w| w.id == STAR + i && matches!(&w.kind, Kind::Pill { primary, .. } if primary.value > 0.5))).map(|i| i as u8 + 1)
    }
}

impl Modal for Survey {
    fn scene(&mut self) -> &mut Scene {
        &mut self.scene
    }
    fn size(&self) -> (i32, i32) {
        (self.w, self.h)
    }
    fn paint(&mut self, c: &Canvas) {
        paint_frame(c, self.w, self.h);
        paint_header(c, self.w, &tr(q::TITLE), true, self.k);
        let font = th().pick("Text Regular", 11.25);
        for (text, r) in &self.lines {
            c.text(text, &font, *r, th().p().body, ONE);
        }
    }
    fn event(&mut self, ev: Ev, host: &mut Host) {
        match (ev.id, ev.what) {
            (CLOSE, _) | (SKIP, What::Click) => {
                if self.scene.checked(NEVER) {
                    self.q.set_never(true);
                }
                host.close();
            }
            (id, What::Click) if (STAR..STAR + q::STARS as u32).contains(&id) => {
                let n = (id - STAR) as u8 + 1;
                self.q.set_rating(n);
                for i in 0..q::STARS as u32 {
                    self.scene.pill_jump(STAR + i, i + 1 == n as u32);
                }
            }
            (id, What::Changed) if id >= PROB && id < PROB + self.keys.len() as u32 => {
                self.q.toggle_problem(self.keys[(id - PROB) as usize]);
            }
            (FROZE, What::Changed) => self.q.set_froze(self.scene.checked(FROZE)),
            (NEVER, What::Changed) => self.q.set_never(self.scene.checked(NEVER)),
            (SEND, What::Click) | (NOTE, What::Enter) => {
                self.q.set_note(&self.scene.text_of(NOTE));
                self.q.set_never(self.scene.checked(NEVER));
                self.sent = true;
                host.close();
            }
            _ => {}
        }
    }
}

/// Asks the questions over `owner`; the answers when the player sent some (and "Don't ask again" is kept).
pub fn ask(owner: Option<HWND>, pkg: &crate::ui_logic::Package, crashed: bool) -> Option<crate::history::Survey> {
    let mut d = Survey::new(scale_for(owner), crashed);
    run_modal(owner, &mut d);
    if d.questionnaire().never() {
        let _ = q::set_enabled(pkg, false);
    }
    (d.sent && !d.questionnaire().empty()).then(|| d.questionnaire().answers())
}

/// The popup as a picture, for the screenshots.
pub fn picture(crashed: bool) -> super::gdi::GdiBitmap {
    let mut d = Survey::new(scale_for(None), crashed);
    d.q.set_rating(4);
    d.scene.pill_jump(STAR + 3, true);
    d.scene.set_checked(PROB, true, false);
    d.q.toggle_problem(d.keys[0]);
    render(&mut d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_survey_collects_rating_and_problems() {
        let mut d = Survey::new(1.0, true);
        let mut host = Host { hwnd: Default::default(), closing: false, redraw: false };
        d.event(Ev { id: STAR + 3, what: What::Click }, &mut host);
        d.event(Ev { id: PROB + 1, what: What::Changed }, &mut host);
        d.event(Ev { id: SEND, what: What::Click }, &mut host);
        assert!(d.sent && host.closing);
        let a = d.questionnaire().answers();
        assert_eq!(a.rating, Some(4));
        assert_eq!(a.problems.len(), 1);
        assert_eq!(a.froze, Some(true));
        assert_eq!(d.stars(), Some(4));
    }
}
