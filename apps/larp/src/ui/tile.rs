// Ported from Ignition's Controls.cs, (c) 2026 zro, MIT License (licenses/IGNITION-MIT.txt).
//! `Tile` from `Controls.cs`: a tile on the Play page. Classic: a black frame, the art (a big letter or
//! icon) and a caption; Card (showcase) and Poster (dashboard, library) with a crop of the picture.
//! Based on Ignition by zro (MIT).

use super::anim::mix;
use super::controls::{Canvas, Control, TileData, TileLook};
use super::gdi::Tf;
use super::gdip::{Color, Fill, Pen, Rect, RectF};
use super::theme::{rounded_exact, th};

const ONE: Tf = Tf(Tf::SINGLE_LINE.0 | Tf::END_ELLIPSIS.0 | Tf::NO_PADDING.0);

fn draw_art(c: &Canvas, ctl: &Control, t: &TileData, r: Rect, radius: f32, icon_pt: f32, hv: f32) {
    let g = c.g;
    let path = rounded_exact(r.f(), radius);
    let state = g.save();
    g.clip_path(&path);
    if let Some(src) = &t.source {
        g.high_quality_images(true);
        let aspect = r.w as f32 / r.h as f32;
        let mut sh = src.h as f32 / t.zoom;
        let mut sw = sh * aspect;
        if sw > src.w as f32 {
            sw = src.w as f32;
            sh = sw / aspect;
        }
        let sr = RectF::new((src.w as f32 - sw) * t.focus, (src.h as f32 - sh) * 0.45, sw, sh);
        g.draw_image(src, r.f(), sr, 1.0);
    } else {
        g.fill_rect(r.f(), Fill::Linear(r.f(), Color::rgb(70, 70, 74), Color::rgb(24, 24, 26), 90.0));
    }
    g.fill_rect(r.f(), Color::argb((96.0 - 50.0 * hv) as u8, 0, 0, 0));
    g.restore(state);
    // one line, or GDI ignores the vertical centring and the glyph sits at the top of the picture
    c.text(&t.glyph, &th().mdl2(icon_pt), r, if ctl.enabled { Color::WHITE } else { Color::rgb(150, 150, 150) }, Tf(Tf::H_CENTER.0 | Tf::V_CENTER.0 | Tf::NO_PADDING.0 | Tf::SINGLE_LINE.0));
}

pub fn paint(ctl: &Control, t: &TileData, c: &Canvas) {
    let th_ = th();
    let g = c.g;
    g.smooth(true);
    let k = c.k;
    let hv = if ctl.enabled { ctl.hover.value } else { 0.0 };
    let (w, h) = (ctl.b.w, ctl.b.h);
    let kf = th_.pick("Text Bold", 7.5);
    let tf = th_.pick("Text Bold", 10.0);
    let sf = th_.small();
    let lh = |f: &super::gdi::FontSpec| c.measure("Xg", f, 0, Tf::NO_PADDING).1;
    match t.look {
        TileLook::Card => {
            let r = RectF::new(0.5, 0.5, w as f32 - 1.0, h as f32 - 1.0);
            let path = rounded_exact(r, 12.0 * k);
            g.fill_path(&path, mix(Color::argb(205, 16, 16, 18), Color::argb(228, 34, 34, 38), hv));
            g.draw_path(&path, Pen::new(mix(Color::argb(36, 255, 255, 255), Color::argb(96, 255, 255, 255), hv), 1.0));
            let pad = (10.0 * k) as i32;
            let (th2, ) = (h - pad * 2,);
            let tw = (th2 as f32 * 1.3) as i32;
            draw_art(c, ctl, t, Rect::new(pad, pad, tw, th2), 8.0 * k, 17.0, hv);
            let x = pad + tw + (14.0 * k) as i32;
            let wd = w - x - (12.0 * k) as i32;
            let mut y = pad + (2.0 * k) as i32;
            if !t.kicker.is_empty() {
                c.text(&t.kicker, &kf, Rect::new(x, y, wd, (16.0 * k) as i32), th_.p().accent, ONE);
                y += c.measure(&t.kicker, &kf, 0, Tf::NO_PADDING).1 + (4.0 * k) as i32;
            }
            let sh = if t.sub.is_empty() { 0 } else { lh(&sf) };
            let bottom = h - pad - if sh > 0 { sh + (4.0 * k) as i32 } else { 0 };
            c.text(&t.title, &tf, Rect::new(x, y, wd, (bottom - y).max(0)), if ctl.enabled { Color::WHITE } else { Color::rgb(130, 130, 130) }, Tf(Tf::WORD_BREAK.0 | Tf::END_ELLIPSIS.0 | Tf::NO_PADDING.0));
            if sh > 0 {
                c.text(&t.sub, &sf, Rect::new(x, h - pad - sh, wd, sh), Color::rgb(150, 150, 156), ONE);
            }
        }
        TileLook::Poster => {
            let gap = (4.0 * k) as i32;
            let caption_h = (if t.on_surface { lh(&kf) + gap + (16.0 * k) as i32 } else { (10.0 * k) as i32 }) + lh(&tf) + gap + lh(&sf) + (8.0 * k) as i32;
            let art: Rect;
            let p = th_.p();
            if t.on_surface {
                let r = RectF::new(0.5, 0.5, w as f32 - 1.0, h as f32 - 1.0);
                let path = rounded_exact(r, 12.0 * k);
                g.fill_path(&path, mix(p.surface, p.control_hover, hv * 0.6));
                g.draw_path(&path, Pen::new(mix(p.surface_line, p.accent, hv * 0.7), 1.0));
                let m = (8.0 * k) as i32;
                art = Rect::new(m, m, w - m * 2, h - caption_h - m);
                draw_art(c, ctl, t, art, 8.0 * k, 26.0, hv);
            } else {
                art = Rect::new((1.5 * k) as i32, (1.5 * k) as i32, w - (3.0 * k) as i32, h - caption_h);
                draw_art(c, ctl, t, art, 14.0 * k, 26.0, hv);
                if hv > 0.01 {
                    g.draw_path(&rounded_exact(art.f(), 14.0 * k), Pen::new(Color::argb((255.0 * hv) as u8, p.accent.r, p.accent.g, p.accent.b), 2.5 * k));
                }
                if !t.kicker.is_empty() {
                    let ks = c.measure(&t.kicker, &kf, 0, Tf::NO_PADDING);
                    let chip = RectF::new(art.x as f32 + 10.0 * k, art.y as f32 + 10.0 * k, ks.0 as f32 + 16.0 * k, ks.1 as f32 + 8.0 * k);
                    g.fill_path(&rounded_exact(chip, chip.h / 2.0), Color::WHITE);
                    c.text(&t.kicker, &kf, Rect::new(chip.x.round() as i32, chip.y.round() as i32, chip.w.round() as i32, chip.h.round() as i32), Color::rgb(17, 17, 17), Tf(Tf::H_CENTER.0 | Tf::V_CENTER.0 | Tf::NO_PADDING.0));
                }
            }
            let x = if t.on_surface { (14.0 * k) as i32 } else { art.x + (2.0 * k) as i32 };
            let wd = w - x - (10.0 * k) as i32;
            let mut y = art.bottom() + ((if t.on_surface { 12.0 } else { 10.0 }) * k) as i32;
            if t.on_surface && !t.kicker.is_empty() {
                c.text(&t.kicker, &kf, Rect::new(x, y, wd, lh(&kf)), p.accent, ONE);
                y += lh(&kf) + gap;
            }
            c.text(&t.title, &tf, Rect::new(x, y, wd, lh(&tf)), if ctl.enabled { p.heading } else { p.disabled }, ONE);
            y += lh(&tf) + gap;
            if !t.sub.is_empty() {
                c.text(&t.sub, &sf, Rect::new(x, y, wd, lh(&sf)), p.muted, ONE);
            }
        }
        TileLook::Classic => {
            let sv = ctl.sel.value;
            let lv = hv.max(sv);
            g.fill_rect(RectF::new(0.0, 0.0, w as f32, h as f32), Color::BLACK);
            let frame = (3.0 * k).round() as i32;
            let caption_h = (40.0 * k).round() as i32;
            let art = Rect::new(frame, frame, w - frame * 2, h - frame - caption_h);
            g.fill_rect(art.f(), Fill::Linear(art.f(), mix(Color::rgb(42, 42, 42), Color::rgb(64, 64, 64), lv), mix(Color::rgb(16, 16, 16), Color::rgb(24, 24, 24), lv), 90.0));
            let glyph_color = if !ctl.enabled { Color::rgb(80, 80, 80) } else { mix(mix(Color::rgb(160, 160, 160), Color::rgb(225, 225, 225), hv), th_.p().accent, sv) };
            let gf = if t.is_icon { th_.mdl2(40.0) } else { th_.card_glyph() };
            // one line, or GDI ignores the vertical centring and the glyph sits at the top of the box
            c.text(&t.glyph, &gf, art, glyph_color, Tf(Tf::H_CENTER.0 | Tf::V_CENTER.0 | Tf::SINGLE_LINE.0));
            if let Some(o) = &t.overline {
                c.text(o, &th_.pick("Text Regular", 10.0), Rect::new(art.x, art.bottom() - (30.0 * k) as i32, art.w, (20.0 * k) as i32), Color::rgb(120, 120, 120), Tf::H_CENTER);
            }
            if sv > 0.01 {
                let d = 24.0 * k * (0.6 + 0.4 * sv);
                let badge = RectF::new(art.right() as f32 - d - 9.0 * k, art.y as f32 + 9.0 * k, d, d);
                let a = th_.p().accent;
                g.fill_ellipse(badge, Color::argb((255.0 * sv) as u8, a.r, a.g, a.b));
                g.draw_lines(Pen::new(Color::argb((255.0 * sv) as u8, 0, 0, 0), 2.0 * k).round(), &[(badge.x + d * 0.27, badge.y + d * 0.52), (badge.x + d * 0.44, badge.y + d * 0.68), (badge.x + d * 0.74, badge.y + d * 0.34)]);
            }
            c.text(&t.title, &th_.pick("Text Bold", 9.0), Rect::new((12.0 * k) as i32, art.bottom(), w - (24.0 * k) as i32, caption_h - frame), if ctl.enabled { Color::WHITE } else { Color::rgb(130, 130, 130) }, Tf(Tf::SINGLE_LINE.0 | Tf::V_CENTER.0 | Tf::END_ELLIPSIS.0 | Tf::NO_PADDING.0));
            let border = hv * (1.0 - sv);
            if border > 0.01 {
                g.draw_rect(RectF::new(0.0, 0.0, w as f32 - 1.0, h as f32 - 1.0), Pen::new(Color::argb((255.0 * border) as u8, 110, 110, 110), 2.0).inset());
            }
        }
    }
}
