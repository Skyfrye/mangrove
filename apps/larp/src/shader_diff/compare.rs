//! Comparing the outputs of two runs: bit for bit, or within a ULP tolerance for floats.

use super::world::Outputs;

#[derive(Debug, Default, Clone)]
pub struct Cmp {
    pub dwords: usize,
    pub differing: usize,
    /// Differing dwords that are both finite floats (or both NaN) within the tolerance.
    pub within_tolerance: usize,
    /// The first difference: resource, dword index, A's and B's bits.
    pub first: Option<(String, usize, u32, u32)>,
    /// Over the differing dwords whose two values are finite floats.
    pub max_ulp: u64,
    pub max_rel: f64,
    /// Differing dwords where either value is not a finite float.
    pub nonfinite: usize,
    pub per_resource: Vec<(String, usize)>,
    pub shape_mismatch: Option<String>,
    /// Dwords left out because the program's own two runs disagree there.
    pub masked: usize,
}

impl Cmp {
    /// No dword differs at all.
    pub fn exact(&self) -> bool {
        self.differing == 0 && self.shape_mismatch.is_none()
    }
    /// Every differing dword is within the tolerance.
    pub fn tolerated(&self) -> bool {
        self.shape_mismatch.is_none() && self.differing == self.within_tolerance
    }
}

fn ordered(bits: u32) -> i64 {
    if bits >> 31 != 0 { -i64::from(bits & 0x7fff_ffff) } else { i64::from(bits) }
}

pub fn ulp_distance(a: u32, b: u32) -> u64 {
    (ordered(a) - ordered(b)).unsigned_abs()
}

/// The dwords where two runs of the same translation disagree: unstable (a race in the
/// program, or reads of what it never wrote), skipped when comparing translations.
pub fn unstable(a: &Outputs, b: &Outputs) -> Vec<Vec<bool>> {
    a.parts
        .iter()
        .zip(&b.parts)
        .map(|((_, x), (_, y))| x.chunks_exact(4).zip(y.chunks_exact(4)).map(|(p, q)| p != q).collect())
        .collect()
}

pub fn compare(a: &Outputs, b: &Outputs, ulp: u64) -> Cmp {
    compare_masked(a, b, ulp, &[])
}

pub fn compare_masked(a: &Outputs, b: &Outputs, ulp: u64, mask: &[Vec<bool>]) -> Cmp {
    let mut c = Cmp::default();
    if a.parts.len() != b.parts.len() {
        c.shape_mismatch = Some(format!("{} outputs against {}", a.parts.len(), b.parts.len()));
        return c;
    }
    for (pi, ((na, da), (nb, db))) in a.parts.iter().zip(&b.parts).enumerate() {
        if na != nb || da.len() != db.len() {
            c.shape_mismatch = Some(format!("output {na} ({} bytes) against {nb} ({} bytes)", da.len(), db.len()));
            return c;
        }
        let mut here = 0;
        for (i, (x, y)) in da.chunks_exact(4).zip(db.chunks_exact(4)).enumerate() {
            c.dwords += 1;
            if mask.get(pi).and_then(|m| m.get(i)).copied().unwrap_or(false) {
                c.masked += 1;
                continue;
            }
            let (p, q) = (u32::from_le_bytes(x.try_into().unwrap()), u32::from_le_bytes(y.try_into().unwrap()));
            if p == q {
                continue;
            }
            here += 1;
            c.differing += 1;
            if c.first.is_none() {
                c.first = Some((na.clone(), i, p, q));
            }
            let (fp, fq) = (f32::from_bits(p), f32::from_bits(q));
            if fp.is_nan() && fq.is_nan() {
                c.within_tolerance += 1;
                continue;
            }
            if !fp.is_finite() || !fq.is_finite() {
                c.nonfinite += 1;
                continue;
            }
            let d = ulp_distance(p, q);
            c.max_ulp = c.max_ulp.max(d);
            let rel = f64::from((fp - fq).abs()) / f64::from(fp.abs().max(fq.abs())).max(1e-30);
            if rel > c.max_rel {
                c.max_rel = rel;
            }
            if d <= ulp {
                c.within_tolerance += 1;
            }
        }
        if here > 0 {
            c.per_resource.push((na.clone(), here));
        }
    }
    c
}

impl std::fmt::Display for Cmp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(s) = &self.shape_mismatch {
            return write!(f, "outputs differ in shape: {s}");
        }
        write!(f, "{}/{} dwords differ", self.differing, self.dwords)?;
        if let Some((n, i, p, q)) = &self.first {
            write!(f, "; first: {n}[{i}] {p:#010x} ({}) vs {q:#010x} ({})", f32::from_bits(*p), f32::from_bits(*q))?;
        }
        if self.differing > 0 {
            write!(f, "; max {} ulp, rel {:.3e}, {} non-finite", self.max_ulp, self.max_rel, self.nonfinite)?;
            let parts: Vec<String> = self.per_resource.iter().take(4).map(|(n, k)| format!("{n}:{k}")).collect();
            write!(f, "; in {}", parts.join(", "))?;
        }
        Ok(())
    }
}
