//! The host calls of the forms of indexed draws (`LARP_MESHVS_INDEXED=1`, off by default).
//!
//! Such a form runs its program's vertex part once, for the lane `SV_VertexID` names, and
//! leaves what joins the vertices to the index buffer: a group is one indexed draw of the
//! form's `vertices` indices, three local corner numbers a triangle slot, an empty slot
//! 0, 0, 0 (no area, and no vertex run beyond the first's). Record k is (vertices, 1, start,
//! 0, k): one instance that starts at instance k, so the group stream gives it k. The records
//! are ours and never change, as the plain form's: what fills the index buffer can make a
//! wrong triangle, never a longer draw.
//!
//! Until the title's own triangle lists are fed in, every group is given the same made-up
//! list ([`pattern`]): the picture is WRONG, and the cost near the real one. For measuring
//! only.

use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMMAND_SIGNATURE_DESC, D3D12_DRAW_INDEXED_ARGUMENTS, D3D12_INDEX_BUFFER_VIEW, D3D12_INDIRECT_ARGUMENT_DESC,
    D3D12_INDIRECT_ARGUMENT_TYPE_DRAW_INDEXED, ID3D12CommandSignature, ID3D12Device, ID3D12GraphicsCommandList, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R16_UINT;

use super::fixed::{MOST_GROUPS, buffer};

/// The most indices a group has: 128 triangle slots.
const MOST_INDICES: u32 = 384;

/// The triangles a group of [`pattern`] has: the counted mean of the title's.
const PATTERN_TRIANGLES: usize = 72;

/// The made-up triangle list of one group: a net of six by ten corners, row by row, cut at
/// [`PATTERN_TRIANGLES`]; the slots after it are 0, 0, 0.
fn pattern() -> Vec<u16> {
    const WIDE: u16 = 6;
    let mut words: Vec<u16> = (0..9u16)
        .flat_map(|row| (0..WIDE - 1).map(move |col| row * WIDE + col))
        .flat_map(|a| [a, a + 1, a + WIDE, a + 1, a + WIDE + 1, a + WIDE])
        .take(3 * PATTERN_TRIANGLES)
        .collect();
    words.resize(MOST_INDICES as usize, 0);
    words
}

/// The draw records of an index count, a group's indices from the buffer's start.
fn record_words(indices: u32) -> Vec<u32> {
    (0..MOST_GROUPS).flat_map(|k| [indices, 1, 0, 0, k]).collect()
}

pub(crate) struct Indexed {
    device: ID3D12Device,
    signature: ID3D12CommandSignature,
    #[allow(dead_code)]
    corners: ID3D12Resource,
    view: D3D12_INDEX_BUFFER_VIEW,
    /// By index count.
    records: Mutex<Vec<(u32, ID3D12Resource)>>,
}

// SAFETY: D3D12 objects are free-threaded; the view is plain numbers.
unsafe impl Send for Indexed {}
// SAFETY: as above.
unsafe impl Sync for Indexed {}

impl Indexed {
    fn new(device: &ID3D12Device) -> windows::core::Result<Indexed> {
        let words: Vec<u32> = pattern().chunks_exact(2).map(|p| u32::from(p[0]) | u32::from(p[1]) << 16).collect();
        let corners = buffer(device, &words)?;
        let view = D3D12_INDEX_BUFFER_VIEW {
            // SAFETY: a plain query of a live buffer.
            BufferLocation: unsafe { corners.GetGPUVirtualAddress() },
            SizeInBytes: size_of_val(&words[..]) as u32,
            Format: DXGI_FORMAT_R16_UINT,
        };
        let argument = D3D12_INDIRECT_ARGUMENT_DESC { Type: D3D12_INDIRECT_ARGUMENT_TYPE_DRAW_INDEXED, ..Default::default() };
        let desc = D3D12_COMMAND_SIGNATURE_DESC {
            ByteStride: size_of::<D3D12_DRAW_INDEXED_ARGUMENTS>() as u32,
            NumArgumentDescs: 1,
            pArgumentDescs: &argument,
            NodeMask: 0,
        };
        let mut signature: Option<ID3D12CommandSignature> = None;
        // SAFETY: the description points at a live argument; a draw needs no root signature.
        unsafe { device.CreateCommandSignature(&desc, None, &mut signature)? };
        Ok(Indexed {
            device: device.clone(),
            signature: signature.ok_or_else(windows::core::Error::empty)?,
            corners,
            view,
            records: Mutex::new(Vec::new()),
        })
    }

    /// The draw records of `indices` a group, made at the first ask (where a pipeline of such
    /// a form is made: never on a recording thread).
    pub(crate) fn records(&self, indices: u32) -> windows::core::Result<ID3D12Resource> {
        let mut records = self.records.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, made)) = records.iter().find(|(n, _)| *n == indices) {
            return Ok(made.clone());
        }
        let made = buffer(&self.device, &record_words(indices))?;
        records.push((indices, made.clone()));
        Ok(made)
    }

    /// The index buffer on the list.
    ///
    /// # Safety
    /// `list` is recording.
    pub(crate) unsafe fn bind(&self, list: &ID3D12GraphicsCommandList) {
        // SAFETY: by the caller; the view is of a buffer that lives as long as `self`.
        unsafe { list.IASetIndexBuffer(Some(&self.view)) };
    }

    /// A direct mesh call of `groups` groups: that many of `records`, a draw each (a group's
    /// indices are its own, which instances of one draw cannot have).
    ///
    /// # Safety
    /// `list` is recording, with a pipeline of the form `records` are of, the group stream and
    /// the index buffer set.
    pub(crate) unsafe fn draw(&self, list: &ID3D12GraphicsCommandList, records: &ID3D12Resource, groups: u32) {
        if groups != 0 {
            // SAFETY: by the caller.
            unsafe { list.ExecuteIndirect(&self.signature, groups.min(MOST_GROUPS), records, 0, None, 0) };
        }
    }

    /// An indirect mesh call of one record: as many of `records` as the word at `count_offset`
    /// of `count` says, at most [`MOST_GROUPS`].
    ///
    /// # Safety
    /// As [`Indexed::draw`]; `count` is in the state of indirect arguments and holds four
    /// bytes at `count_offset`.
    pub(crate) unsafe fn execute(&self, list: &ID3D12GraphicsCommandList, records: &ID3D12Resource, count: &ID3D12Resource, count_offset: u64) {
        // SAFETY: by the caller.
        unsafe { list.ExecuteIndirect(&self.signature, MOST_GROUPS, records, 0, count, count_offset) };
    }
}

/// What indexed draws need, made at the first ask; `None` without `LARP_MESHVS_INDEXED=1`, or
/// if the host refused it (no vertex form is drawn then: `HostPipeline::new_vertex`).
pub(crate) fn indexed() -> Option<&'static Indexed> {
    static INDEXED: OnceLock<Option<Indexed>> = OnceLock::new();
    INDEXED
        .get_or_init(|| {
            if !super::options().indexed || super::feed::asked() {
                return None;
            }
            match Indexed::new(&crate::host::host()?.device) {
                Ok(made) => {
                    tracing::warn!("meshvs: LARP_MESHVS_INDEXED=1 with a made-up triangle list: the picture is wrong, for measuring only");
                    Some(made)
                }
                Err(e) => {
                    tracing::warn!(error = %e, "meshvs: indexed draws were refused by the host, no vertex form is drawn");
                    None
                }
            }
        })
        .as_ref()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_records_start_at_their_group() {
        let words = record_words(384);
        assert_eq!((words.len(), size_of::<D3D12_DRAW_INDEXED_ARGUMENTS>()), (5 * 65_535, 20));
        for k in [0usize, 1, 383, 65_534] {
            // SAFETY: five words are a record.
            let r: D3D12_DRAW_INDEXED_ARGUMENTS = unsafe { std::ptr::read(words[5 * k..].as_ptr().cast()) };
            assert_eq!(
                (r.IndexCountPerInstance, r.InstanceCount, r.StartIndexLocation, r.BaseVertexLocation, r.StartInstanceLocation),
                (384, 1, 0, 0, k as u32)
            );
        }
    }

    #[test]
    fn the_pattern_is_a_group_of_whole_triangles() {
        let words = pattern();
        assert_eq!(words.len(), 384);
        let full = words.chunks_exact(3).take_while(|t| t[0] != t[1]).count();
        assert_eq!(full, PATTERN_TRIANGLES);
        assert!(words[3 * full..].iter().all(|&w| w == 0));
        assert!(words.iter().all(|&w| w < 60));
    }
}
