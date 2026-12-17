//! The geometry shader that completes the console's rectangle lists (list
//! topology 17, pipeline topology type 19). A rectangle comes as three
//! vertices, three corners of a screen-aligned rectangle; the hardware
//! draws the whole rectangle and continues every vertex shader output
//! linearly into the fourth corner. The host has no such topology: the
//! draw goes out as a triangle list with this shader behind the translated
//! vertex shader, so vertex counts, vertex numbers, indices and indirect
//! arguments stay the title's, and each rectangle arrives here as one
//! triangle.
//!
//! Which vertex is the corner between the other two varies:
//! the title's full-screen rectangles come as top left, bottom left, bottom
//! right (the second), its tiled lighting as top left, bottom left, top
//! right (the first). The corner is the vertex that shares x with one of
//! the others and y with the other; the fourth vertex lies opposite it,
//! `a + b - corner` for the position and every float output. That holds
//! for three vertices with one positive w (then it is the same in clip
//! space and on the screen, whatever the interpolation mode); three that
//! differ in w, or are not such corners, stay the triangle they make.
//!
//! Flat values are the first vertex's: both triangles start with it (the
//! halves on either side of the diagonal through it, turning as the three
//! vertices do), which is the vertex the host takes a flat input from, and
//! the fourth vertex's integer outputs are the first vertex's.
//!
//! shortcut: that the console takes a rectangle's flat values from its
//! first vertex follows from the hardware's provoking-vertex setting for
//! triangles; it is not measured on a rectangle.

use super::bitcode::{Attr, Bin, Term, V, pred};
use super::container::SigElement;
use super::shader::{Geometry, Shader};
use crate::ShaderError;
use crate::dxbc::{Container, FourCC};

/// Vertices emitted per rectangle: two triangles.
const VERTICES: u32 = 6;

/// The scalars a geometry shader may emit per invocation (vertices times
/// output components).
const MAX_SCALARS: u32 = 1024;

/// The geometry shader (a DXIL container) for rectangle lists drawn with
/// the translated vertex shader `vs` and, if the pipeline has one, the
/// translated pixel shader `ps` (both as [`super::HostShader::dxil`]). Its
/// inputs and outputs are the vertex shader's outputs, register for
/// register, so it links with both. A pixel shader that declares a
/// primitive id gets the rectangle's number, which the host leaves to the
/// geometry stage when there is one.
pub fn rect_list_gs(vs: &[u8], ps: Option<&[u8]>) -> Result<Vec<u8>, ShaderError> {
    let sig = |dxil: &[u8], fourcc| -> Result<Vec<SigElement>, ShaderError> {
        let c = Container::parse(dxil)?;
        match c.part(fourcc) {
            Some(part) => super::signature(part.data),
            None => Ok(Vec::new()),
        }
    };
    let outputs = sig(vs, FourCC::OSG1)?;
    let wanted = match ps {
        Some(ps) => sig(ps, FourCC::ISG1)?,
        None => Vec::new(),
    };
    build(outputs, &wanted)
}

/// [`rect_list_gs`] from the vertex shader's outputs and the pixel
/// shader's inputs.
fn build(mut outputs: Vec<SigElement>, ps_inputs: &[SigElement]) -> Result<Vec<u8>, ShaderError> {
    let unsupported = |what| ShaderError::Unsupported { offset: 0, what };
    if outputs.iter().any(|e| e.row.is_none()) {
        return Err(unsupported("a rectangle list output without a register"));
    }
    let Some(position) = outputs
        .iter()
        .position(|e| e.kind == 3 && e.comp == 9 && e.cols == 4)
    else {
        return Err(unsupported("a rectangle list without a four-component position"));
    };
    for e in &mut outputs {
        // Interpolation as `emit_program` declares a vertex shader's
        // outputs; a geometry shader's inputs carry the same modes.
        e.interp = match (e.kind, e.comp) {
            (3, _) => 4,
            (0 | 6 | 7, 9) => 2,
            (0, _) => 1,
            _ => 0,
        };
        e.usage = e.every_channel();
    }
    let mut s = Shader::new(false);
    s.geometry = Some(Geometry {
        max_vertices: VERTICES,
    });
    s.inputs = outputs.clone();
    // The primitive id the pixel shader declares, as one more output.
    let wanted = ps_inputs
        .iter()
        .find(|e| e.kind == 10 && e.row.is_some())
        .filter(|_| !outputs.iter().any(|o| o.kind == 10));
    let primitive = match wanted {
        Some(e) => {
            // Alone in its columns, and in a row of constant elements.
            let clash = outputs.iter().any(|o| {
                let overlap = o.col < e.col + e.cols && e.col < o.col + o.cols;
                o.row == e.row && (o.interp != 1 || overlap)
            });
            if clash {
                return Err(unsupported(
                    "a rectangle list whose primitive id shares a register with a vertex output",
                ));
            }
            outputs.push(SigElement {
                interp: 1,
                usage: e.every_channel(),
                ..e.clone()
            });
            Some(outputs.len() - 1)
        }
        None => None,
    };
    let scalars: u32 = outputs.iter().map(|e| u32::from(e.cols)).sum();
    if scalars * VERTICES > MAX_SCALARS {
        return Err(unsupported(
            "a rectangle list with more output components than a geometry shader emits",
        ));
    }
    s.outputs = outputs;
    let b = s.entry;

    // Every input of the three vertices: [element][column][vertex].
    let mut corners: Vec<Vec<[V; 3]>> = Vec::new();
    for id in 0..s.inputs.len() {
        let mut columns = Vec::new();
        for col in 0..s.inputs[id].cols {
            columns.push([0, 1, 2].map(|vertex| load(&mut s, id, col, vertex)));
        }
        corners.push(columns);
    }

    // One positive w, and no two vertices in one place.
    let (x, y, w) = (
        corners[position][0],
        corners[position][1],
        corners[position][3],
    );
    let zero = s.m.f32(0);
    let mut plain = s.m.cmp(b, pred::OGT, w[0], zero);
    for &other in &w[1..] {
        let one_w = same(&mut s, other, w[0]);
        plain = both(&mut s, plain, one_w);
    }
    for (i, j) in [(0, 1), (0, 2), (1, 2)] {
        let (same_x, same_y) = (same(&mut s, x[i], x[j]), same(&mut s, y[i], y[j]));
        let together = both(&mut s, same_x, same_y);
        let apart = not(&mut s, together);
        plain = both(&mut s, plain, apart);
    }
    // corner[i]: vertex i is the corner between the other two (the first
    // that shares x with one of them and y with the other).
    let mut corner: Vec<V> = Vec::new();
    for i in 0..3 {
        let (a, c) = ((i + 1) % 3, (i + 2) % 3);
        let (xa, yc) = (same(&mut s, x[i], x[a]), same(&mut s, y[i], y[c]));
        let (xc, ya) = (same(&mut s, x[i], x[c]), same(&mut s, y[i], y[a]));
        let (one, other) = (both(&mut s, xa, yc), both(&mut s, xc, ya));
        let shares = either(&mut s, one, other);
        let mut here = both(&mut s, shares, plain);
        for &found in &corner {
            let earlier = not(&mut s, found);
            here = both(&mut s, here, earlier);
        }
        corner.push(here);
    }

    // What the six emitted vertices carry: [element][column][vertex].
    let mut emitted: Vec<Vec<[V; 6]>> = Vec::new();
    for (id, columns) in corners.iter().enumerate() {
        let float = s.inputs[id].comp == 9;
        let mut out = Vec::new();
        for &[p0, p1, p2] in columns {
            // The fourth vertex: `a + b - corner`. Integers (flat), and
            // three vertices without a corner, keep the first vertex's
            // value; the second triangle of the latter is then empty.
            let mut fourth = p0;
            if float {
                for (k, (a, c, at)) in [(p1, p2, p0), (p2, p0, p1), (p0, p1, p2)]
                    .into_iter()
                    .enumerate()
                {
                    let sum = s.m.bin(b, Bin::Add, a, c);
                    let opposite = s.m.bin(b, Bin::Sub, sum, at);
                    fourth = s.m.select(b, corner[k], opposite, fourth);
                }
            }
            // Corner first: (v0, v1, v3), (v0, v3, v2). Second: (v0, v1,
            // v2), (v0, v2, v3). Third: (v0, v1, v2), (v0, v3, v1).
            let third = s.m.select(b, corner[0], fourth, p2);
            let fifth = s.m.select(b, corner[1], p2, fourth);
            let sixth = s.m.select(b, corner[0], p2, p1);
            let sixth = s.m.select(b, corner[1], fourth, sixth);
            out.push([p0, p1, third, p0, fifth, sixth]);
        }
        emitted.push(out);
    }

    // The rectangle's number: the triangle's, three vertices a rectangle.
    let mut number = None;
    if let Some(id) = primitive {
        let n = s.op(b, "primitiveID.i32", Attr::ReadNone, s.t.i32, 108, &[]);
        number = Some((id, n));
    }
    let stream = s.m.i8(0);
    for vertex in 0..VERTICES as usize {
        for (id, columns) in emitted.iter().enumerate() {
            let name = if s.outputs[id].comp == 9 {
                "storeOutput.f32"
            } else {
                "storeOutput.i32"
            };
            for (col, values) in columns.iter().enumerate() {
                let args = [
                    s.m.i32(id as u32),
                    s.m.i32(0),
                    s.m.i8(col as u8),
                    values[vertex],
                ];
                s.op(b, name, Attr::NoUnwind, s.t.void, 5, &args);
            }
        }
        if let Some((id, n)) = number {
            let args = [s.m.i32(id as u32), s.m.i32(0), s.m.i8(0), n];
            s.op(b, "storeOutput.i32", Attr::NoUnwind, s.t.void, 5, &args);
        }
        s.op(b, "emitStream", Attr::NoUnwind, s.t.void, 97, &[stream]);
        // The strip ends after the first triangle.
        if vertex == 2 {
            s.op(b, "cutStream", Attr::NoUnwind, s.t.void, 98, &[stream]);
        }
    }
    s.m.terminate(b, Term::Ret);
    // (what the signatures give that a host container cannot declare: an error)
    s.try_finish().map_err(unsupported)
}

/// Column `col` of input `id` at vertex `vertex` of the triangle.
fn load(s: &mut Shader, id: usize, col: u8, vertex: u32) -> V {
    let (name, ty) = if s.inputs[id].comp == 9 {
        ("loadInput.f32", s.t.f32)
    } else {
        ("loadInput.i32", s.t.i32)
    };
    let args = [
        s.m.i32(id as u32),
        s.m.i32(0),
        s.m.i8(col),
        s.m.i32(vertex),
    ];
    let entry = s.entry;
    s.op(entry, name, Attr::ReadNone, ty, 4, &args)
}

/// Two floats are equal.
fn same(s: &mut Shader, a: V, b: V) -> V {
    let entry = s.entry;
    s.m.cmp(entry, pred::OEQ, a, b)
}

fn both(s: &mut Shader, a: V, b: V) -> V {
    let entry = s.entry;
    s.m.bin(entry, Bin::And, a, b)
}

fn either(s: &mut Shader, a: V, b: V) -> V {
    let entry = s.entry;
    s.m.bin(entry, Bin::Or, a, b)
}

fn not(s: &mut Shader, a: V) -> V {
    let (entry, on) = (s.entry, s.m.bool(true));
    s.m.bin(entry, Bin::Xor, a, on)
}

/// Zero-GS rectangle-list expansion directly inside a vertex shader (`LARP_ZERO_GS_RECT=1`):
/// translates a `SV_VertexID`-only vertex shader so each console 3-vertex rectangle is emitted
/// directly as 6 triangle-list vertices (2 triangles covering the rectangle, linearly
/// extrapolating float outputs into the fourth corner `a + b - corner`), removing the geometry
/// stage completely.
pub fn translate_rect_vs(container: &[u8]) -> Result<super::HostShader, ShaderError> {
    super::lower::with_rect_vs(|| super::translate_as(container, super::reuse::Variant::Normal, false))
}

impl Shader {
    /// Rewrites a vertex shader's module in place so host `SV_VertexID = 6 * rect + slot`
    /// (`slot` in `0..6`) emits two triangles matching [`rect_list_gs`].
    pub(super) fn end_rect_vs(&mut self) -> Result<(), &'static str> {
        if self.pixel || self.mesh.is_some() || self.threads.is_some() || self.geometry.is_some() {
            return Err("zero-gs rect expansion applies to vertex shaders alone");
        }
        if self.inputs.iter().any(|e| e.kind == 0) {
            return Err("zero-gs rect vertex shader reads vertex-buffer inputs");
        }
        let Some(vid_input) = self.inputs.iter().position(|e| e.kind == 1) else {
            return Err("zero-gs rect vertex shader has no SV_VertexID input");
        };
        let Some(pos_out) = self
            .outputs
            .iter()
            .position(|e| e.kind == 3 && e.comp == 9 && e.cols == 4 && !e.half)
        else {
            return Err("zero-gs rect vertex shader has no 4-component float SV_Position output");
        };
        if self.outputs.iter().any(|e| e.row.is_none() || e.comp != 9 || e.half) {
            return Err("zero-gs rect vertex shader has non-float or unallocated outputs");
        }
        let out_cols: Vec<u8> = self.outputs.iter().map(|e| e.cols).collect();
        self.m.expand_rect_vs(vid_input as u32, pos_out as u32, &out_cols)?;
        self.inputs[vid_input].usage |= 1;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn end_rect_vs_transforms_simple_rect_vertex_shader_and_validates() {
        // Minimal SV_VertexID-only VS outputting SV_Position (corner 0: TL, BL, TR).
        let mut s = Shader::new(false);
        s.inputs = vec![SigElement {
            name: "SV_VertexID".into(),
            index: 0,
            kind: 1,
            comp: 5,
            interp: 0,
            row: Some(0),
            col: 0,
            cols: 1,
            usage: 1,
            half: false,
        }];
        s.outputs = vec![SigElement {
            name: "SV_Position".into(),
            index: 0,
            kind: 3,
            comp: 9,
            interp: 4,
            row: Some(0),
            col: 0,
            cols: 4,
            usage: 0xf,
            half: false,
        }];
        let b = s.entry;
        let i32t = s.t.i32;
        let f32t = s.t.f32;
        let args = [s.m.i32(0), s.m.i32(0), s.m.i8(0), s.m.undef(i32t)];
        let vid = s.op(b, "loadInput.i32", Attr::ReadNone, i32t, 4, &args);
        let three = s.m.i32(3);
        let one = s.m.i32(1);
        let two = s.m.i32(2);
        let local = s.m.bin(b, Bin::URem, vid, three);
        let is1 = s.m.cmp(b, pred::EQ, local, one);
        let is2 = s.m.cmp(b, pred::EQ, local, two);
        let neg1 = s.m.f32((-1.0f32).to_bits());
        let pos1 = s.m.f32(1.0f32.to_bits());
        let zero = s.m.f32(0.0f32.to_bits());
        let px = s.m.select(b, is2, pos1, neg1);
        let py = s.m.select(b, is1, neg1, pos1);
        let _ = f32t;
        for (col, val) in [(0u8, px), (1, py), (2, zero), (3, pos1)] {
            let st = [s.m.i32(0), s.m.i32(0), s.m.i8(col), val];
            s.op(b, "storeOutput.f32", Attr::NoUnwind, s.t.void, 5, &st);
        }
        s.m.terminate(b, Term::Ret);
        s.end_rect_vs().expect("end_rect_vs should succeed");
        let mut dxil = s.try_finish().expect("finish DXIL");
        #[cfg(windows)]
        if let Some(path) = super::super::validator::Validator::default_path() {
            let mut v = super::super::validator::Validator::load(Some(&path)).expect("load dxil.dll");
            v.validate(&mut dxil).expect("rect VS DXIL must validate");
        }
    }

    #[test]
    fn end_rect_vs_rejects_vertex_buffer_inputs() {
        let mut s = Shader::new(false);
        s.inputs = vec![SigElement {
            name: "POSITION".into(),
            index: 0,
            kind: 0,
            comp: 9,
            interp: 0,
            row: Some(0),
            col: 0,
            cols: 4,
            usage: 0xf,
            half: false,
        }];
        s.outputs = vec![SigElement {
            name: "SV_Position".into(),
            index: 0,
            kind: 3,
            comp: 9,
            interp: 4,
            row: Some(0),
            col: 0,
            cols: 4,
            usage: 0xf,
            half: false,
        }];
        s.m.terminate(s.entry, Term::Ret);
        assert!(s.end_rect_vs().is_err());
    }

    #[test]
    #[ignore = "requires LARP_TEST_CONTAINERS pointing at .vertex.cdxil shader containers"]
    fn validate_rect_vs_on_tiled_lighting_containers() {
        let dir = std::env::var("LARP_TEST_CONTAINERS").expect("set LARP_TEST_CONTAINERS");
        #[cfg(windows)]
        let mut val = super::super::validator::Validator::load(
            super::super::validator::Validator::default_path().as_deref(),
        )
        .expect("load dxil.dll");
        for hash in ["25ebc92075b62822", "72c739b61097456d", "1d7b30217b395cd8"] {
            let path = std::path::Path::new(&dir).join(format!("{hash}.vertex.cdxil"));
            if !path.exists() {
                continue;
            }
            let bytes = std::fs::read(&path).unwrap();
            let mut out = translate_rect_vs(&bytes)
                .unwrap_or_else(|e| panic!("{hash} translate_rect_vs failed: {e}"));
            println!("{hash}: rect_vs ok ({} bytes)", out.dxil.len());
            #[cfg(windows)]
            val.validate(&mut out.dxil)
                .unwrap_or_else(|e| panic!("{hash} rect_vs failed dxil.dll validation: {e}"));
        }
        // A VS that reads vertex-buffer inputs must be cleanly rejected so host falls back to GS.
        let vb_path = std::path::Path::new(&dir).join("e732a8b4bea4c0dd.vertex.cdxil");
        if vb_path.exists() {
            let bytes = std::fs::read(&vb_path).unwrap();
            assert!(translate_rect_vs(&bytes).is_err(), "VB-reading VS must not bypass rect_list_gs");
        }
    }
}
