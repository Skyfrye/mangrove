//! The values a program's user-data dwords get, and the table layout they imply.

use std::collections::{BTreeMap, HashMap};

use larp_shader::emit::HostShader;
use larp_shader::{Container, FourCC, ResourceType, RootType};

/// SplitMix64: the harness's only source of randomness (seeded, so a run is repeatable).
#[derive(Clone)]
pub struct Rng(pub u64);

impl Rng {
    pub fn new(seed: u64) -> Rng {
        Rng(seed ^ 0x9e37_79b9_7f4a_7c15)
    }
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    pub fn u32(&mut self) -> u32 {
        (self.next() >> 16) as u32
    }
    pub fn below(&mut self, n: u32) -> u32 {
        (self.next() % u64::from(n.max(1))) as u32
    }
    /// A dword for a buffer: a mix of small integers, floats and full-range bits, so that
    /// indices stay in range and float math stays finite most of the time.
    pub fn data_dword(&mut self) -> u32 {
        match self.below(20) {
            0..=6 => self.below(64),
            7..=12 => (self.below(40_000) as f32 / 10_000.0).to_bits(),
            13..=15 => (self.below(20_000) as f32 / 10_000.0 - 1.0).to_bits(),
            16 => (self.below(1000) as f32 * 0.25).to_bits(),
            _ => self.u32(),
        }
    }
}

pub fn hash_str(s: &str) -> u64 {
    let h = blake3::hash(s.as_bytes());
    u64::from_le_bytes(h.as_bytes()[..8].try_into().unwrap())
}

/// Entries in one table's list in the lists buffer (`SLOT_TABLES`).
pub const LIST_ENTRIES: u32 = 1024;

#[derive(Debug, Clone)]
pub struct UserPlan {
    /// The user-data dwords, index = dword.
    pub values: Vec<u32>,
    /// View tables by root parameter: the first dword of the table's list.
    pub list_base: BTreeMap<u8, u32>,
    /// Sampler tables by root parameter: the first sampler index.
    pub sampler_base: BTreeMap<u8, u32>,
    /// Which user-data dword is which kind (for reports).
    pub kinds: Vec<(u32, String)>,
    /// Root types the plan could only fill with a guess.
    pub guesses: Vec<String>,
}

impl UserPlan {
    pub fn map(&self, h: &HostShader) -> HashMap<u32, u32> {
        h.user_data.iter().map(|u| (u.index, self.values[u.index as usize])).collect()
    }
}

/// The root parameters of the container's program that hold sampler tables.
pub fn sampler_slots(container: &[u8], h: &HostShader) -> Vec<u8> {
    let Ok(c) = Container::parse(container) else { return Vec::new() };
    let Some(d) = c.part(FourCC::DXIL) else { return Vec::new() };
    let Ok(progs) = larp_shader::native_programs(d.data) else { return Vec::new() };
    progs
        .iter()
        .filter(|p| p.stage == h.stage)
        .flat_map(|p| p.used.iter())
        .filter(|u| u.kind == ResourceType::Sampler)
        .map(|u| u.slot)
        .collect()
}

/// Plans the user data of `h`. `heap_slots` and the special slots are the harness's layout.
pub fn plan(h: &HostShader, samplers: &[u8], rng: &mut Rng) -> UserPlan {
    let n = h.user_data_dwords() as usize;
    let mut p = UserPlan { values: vec![0; n.max(4)], list_base: BTreeMap::new(), sampler_base: BTreeMap::new(), kinds: Vec::new(), guesses: Vec::new() };
    // A table of samplers can hold views too (8bbcbda6008eaa37 reads raw buffers from its table 0, whose
    // samplers the translation made static): the first one, at 0, is also the first list, so that the
    // other tables' lists begin after it rather than on the same words.
    if let Some(u) = h.user_data.iter().find(|u| u.root == RootType::Table && samplers.contains(&u.slot)) {
        p.list_base.insert(u.slot, 0);
    }
    for u in &h.user_data {
        let i = u.index as usize;
        if i >= p.values.len() {
            continue;
        }
        let (v, what): (u32, String) = match u.root {
            RootType::Constants => {
                // small integers, floats, and a few full-range words
                let v = match rng.below(8) {
                    0..=2 => rng.below(8),
                    3..=5 => (rng.below(30_000) as f32 / 10_000.0).to_bits(),
                    6 => rng.below(1024),
                    _ => rng.u32(),
                };
                (v, "constant".into())
            }
            RootType::Table if samplers.contains(&u.slot) => {
                let next = p.sampler_base.len() as u32 * 64;
                let b = *p.sampler_base.entry(u.slot).or_insert(next);
                (b * 16, "sampler table".into())
            }
            RootType::Table => {
                let next = p.list_base.len() as u32 * LIST_ENTRIES;
                let b = *p.list_base.entry(u.slot).or_insert(next);
                (b * 32, "view table".into())
            }
            RootType::Other(code) => match code {
                0x100 => (super::MEMORY_BASE_SLOT, "memory base slot".into()),
                0x101..=0x102 | 0x103 | 0x104 | 0x109 | 0x10a | 0x10b => (0, format!("host dword {code:#x}")),
                _ => {
                    p.guesses.push(format!("Other({code:#x})"));
                    (0, format!("Other({code:#x})"))
                }
            },
            RootType::Descriptor | RootType::ResourceHeap | RootType::SamplerHeap | RootType::ImmediateSampler => {
                p.guesses.push(format!("{:?}", u.root));
                (rng.u32(), format!("{:?}", u.root))
            }
        };
        p.values[i] = v;
        p.kinds.push((u.index, what));
    }
    p
}
