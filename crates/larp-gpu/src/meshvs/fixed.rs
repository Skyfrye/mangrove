//! The fixed buffers and the two host calls of the vertex form (`LARP_MESHVS=1`).
//!
//! A vertex form reads its group's number from a per-instance word (`LARPGROUP`,
//! `larp_shader::emit::GROUP_SEMANTIC`). Two kinds of buffers, written once and never again,
//! give it that word:
//!
//! - the **group stream**: the words 0, 1, 2 and so on, bound as vertex buffer 0 with a step
//!   of one instance. Instance i reads i.
//! - the **draw records** of a vertex count: record k is (vertices, 1, 0, k): one instance
//!   that starts at instance k, so the group stream gives it k.
//!
//! A direct mesh call of x groups is one instanced draw of x instances ([`Fixed::direct`]).
//! An indirect mesh call of one record is one indirect execution of our records, as many as
//! the first word of the title's record says, which the card reads as the count buffer
//! ([`Fixed::indirect`]). Nothing here is made with the switch off ([`fixed`] is asked only
//! where a vertex form's pipeline is made).
//!
//! Both are in the PC's memory (an upload heap), so the card fetches them over the bus,
//! through its caches, on nearly every mesh call. `LARP_MESHVS_CARD=1` (off by default) makes
//! them in the card's own memory that the CPU maps, the same words, where the host has such
//! heaps (`Host::card_mapped_buffer`, a large BAR); elsewhere they stay as they are.

use std::sync::{Mutex, OnceLock};

#[cfg(test)]
use windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST;
use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMMAND_SIGNATURE_DESC, D3D12_DRAW_ARGUMENTS, D3D12_HEAP_FLAG_NONE, D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_UPLOAD,
    D3D12_INDIRECT_ARGUMENT_DESC, D3D12_INDIRECT_ARGUMENT_TYPE_DRAW, D3D12_INPUT_CLASSIFICATION_PER_INSTANCE_DATA,
    D3D12_INPUT_ELEMENT_DESC, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_BUFFER, D3D12_RESOURCE_STATE_GENERIC_READ,
    D3D12_TEXTURE_LAYOUT_ROW_MAJOR, D3D12_VERTEX_BUFFER_VIEW, ID3D12CommandSignature, ID3D12Device, ID3D12GraphicsCommandList,
    ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R32_UINT, DXGI_SAMPLE_DESC};
use windows::core::PCSTR;

/// The most groups one call draws: the mesh path's own limit for a call's x.
pub(crate) const MOST_GROUPS: u32 = 65_535;

/// The semantic of the group word, with its terminator ([`group_input`]).
const SEMANTIC: &[u8] = b"LARPGROUP\0";

/// The group stream's words: 0 to [`MOST_GROUPS`].
pub(crate) fn group_words() -> Vec<u32> {
    (0..=MOST_GROUPS).collect()
}

/// The draw records of a vertex count: record k draws `vertices` vertices of one instance
/// that starts at instance k.
pub(crate) fn record_words(vertices: u32) -> Vec<u32> {
    (0..MOST_GROUPS).flat_map(|k| [vertices, 1, 0, k]).collect()
}

/// The one element of a vertex form's input layout: the group word, an unsigned word of
/// slot 0 for each instance. `SV_VertexID` needs none.
pub(crate) fn group_input() -> D3D12_INPUT_ELEMENT_DESC {
    D3D12_INPUT_ELEMENT_DESC {
        SemanticName: PCSTR(SEMANTIC.as_ptr()),
        SemanticIndex: 0,
        Format: DXGI_FORMAT_R32_UINT,
        InputSlot: 0,
        AlignedByteOffset: 0,
        InputSlotClass: D3D12_INPUT_CLASSIFICATION_PER_INSTANCE_DATA,
        InstanceDataStepRate: 1,
    }
}

/// Whether the fixed buffers are asked for in the card's memory (`LARP_MESHVS_CARD=1`).
fn in_card_memory() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_MESHVS_CARD").is_ok_and(|v| v.trim() == "1"))
}

/// [`buffer`] in the card's memory, on the host's device; `None` where the host has no such
/// heap or refuses it. It stays mapped and starts in the common state, from which a list's
/// vertex fetch and indirect read take it as it is.
fn card_buffer(words: &[u32]) -> Option<ID3D12Resource> {
    let (made, at) = crate::host::host()?.card_mapped_buffer(crate::hostmem::Pool::Diagnostics, size_of_val(words) as u64)?;
    // SAFETY: a mapping of at least the words' bytes, written once before any list reads it.
    unsafe { std::ptr::copy_nonoverlapping(words.as_ptr(), at.cast::<u32>(), words.len()) };
    Some(made)
}

/// A buffer the card reads, holding `words`.
pub(super) fn buffer(device: &ID3D12Device, words: &[u32]) -> windows::core::Result<ID3D12Resource> {
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size_of_val(words) as u64,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    let mut made: Option<ID3D12Resource> = None;
    let mut at = std::ptr::null_mut();
    // SAFETY: plain creation; the buffer is mapped for the one write of its own bytes.
    unsafe {
        device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_GENERIC_READ, None, &mut made)?;
        let made = made.ok_or_else(windows::core::Error::empty)?;
        made.Map(0, None, Some(&mut at))?;
        std::ptr::copy_nonoverlapping(words.as_ptr(), at.cast::<u32>(), words.len());
        made.Unmap(0, None);
        Ok(made)
    }
}

/// The group stream, the draw records made so far and the signature of their execution.
pub(crate) struct Fixed {
    device: ID3D12Device,
    #[allow(dead_code)]
    groups: ID3D12Resource,
    view: D3D12_VERTEX_BUFFER_VIEW,
    signature: ID3D12CommandSignature,
    /// The buffers are asked for in the card's memory (`LARP_MESHVS_CARD=1`).
    card: bool,
    /// By vertex count.
    records: Mutex<Vec<(u32, ID3D12Resource)>>,
}

// SAFETY: D3D12 objects are free-threaded; the view is plain numbers.
unsafe impl Send for Fixed {}
// SAFETY: as above.
unsafe impl Sync for Fixed {}

impl Fixed {
    /// With `card`, `device` is the host's and the buffers are in its card's memory where it
    /// has a heap for that.
    pub(crate) fn new(device: &ID3D12Device, card: bool) -> windows::core::Result<Fixed> {
        let words = group_words();
        let in_card = if card { card_buffer(&words) } else { None };
        let card = in_card.is_some();
        let groups = in_card.map_or_else(|| buffer(device, &words), Ok)?;
        let view = D3D12_VERTEX_BUFFER_VIEW {
            // SAFETY: a plain query of a live buffer.
            BufferLocation: unsafe { groups.GetGPUVirtualAddress() },
            SizeInBytes: size_of_val(&words[..]) as u32,
            StrideInBytes: 4,
        };
        let argument = D3D12_INDIRECT_ARGUMENT_DESC { Type: D3D12_INDIRECT_ARGUMENT_TYPE_DRAW, ..Default::default() };
        let desc = D3D12_COMMAND_SIGNATURE_DESC {
            ByteStride: size_of::<D3D12_DRAW_ARGUMENTS>() as u32,
            NumArgumentDescs: 1,
            pArgumentDescs: &argument,
            NodeMask: 0,
        };
        let mut signature: Option<ID3D12CommandSignature> = None;
        // SAFETY: the description points at a live argument; a draw needs no root signature.
        unsafe { device.CreateCommandSignature(&desc, None, &mut signature)? };
        Ok(Fixed {
            device: device.clone(),
            groups,
            view,
            signature: signature.ok_or_else(windows::core::Error::empty)?,
            card,
            records: Mutex::new(Vec::new()),
        })
    }

    /// The draw records of `vertices` a group, made at the first ask (where a pipeline of
    /// such a vertex form is made: never on a recording thread).
    pub(crate) fn records(&self, vertices: u32) -> windows::core::Result<ID3D12Resource> {
        let mut records = self.records.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, made)) = records.iter().find(|(v, _)| *v == vertices) {
            return Ok(made.clone());
        }
        let words = record_words(vertices);
        let in_card = if self.card { card_buffer(&words) } else { None };
        let made = in_card.map_or_else(|| buffer(&self.device, &words), Ok)?;
        records.push((vertices, made.clone()));
        Ok(made)
    }

    #[cfg(test)]
    /// The buffers made: the group stream and each vertex count's records.
    pub(crate) fn buffers(&self) -> usize {
        1 + self.records.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    /// The group stream on the list's vertex buffer 0.
    ///
    /// # Safety
    /// `list` is recording.
    pub(crate) unsafe fn bind_groups(&self, list: &ID3D12GraphicsCommandList) {
        // SAFETY: by the caller; the view is of a buffer that lives as long as `self`.
        unsafe { list.IASetVertexBuffers(0, Some(&[self.view])) };
    }

    /// A direct mesh call of `groups` groups in vertex form, on a list that has the
    /// triangle list and the group stream set: instance i is group i.
    ///
    /// # Safety
    /// `list` is recording, with a vertex form's pipeline of `vertices` a group bound.
    pub(crate) unsafe fn draw(list: &ID3D12GraphicsCommandList, vertices: u32, groups: u32) {
        // SAFETY: by the caller.
        unsafe { list.DrawInstanced(vertices, groups.min(MOST_GROUPS), 0, 0) };
    }

    /// An indirect mesh call of one record in vertex form, on a list that has the triangle
    /// list and the group stream set: the card runs as many of `records`
    /// ([`Fixed::records`] of the pipeline's vertex count) as the word at `count_offset` of
    /// `count` says (the first word of the title's record, its x), at most [`MOST_GROUPS`].
    ///
    /// # Safety
    /// `list` is recording, with a vertex form's pipeline of the records' vertex count
    /// bound; `count` is in the state of indirect arguments and holds four bytes at
    /// `count_offset`.
    pub(crate) unsafe fn execute(
        &self,
        list: &ID3D12GraphicsCommandList,
        records: &ID3D12Resource,
        count: &ID3D12Resource,
        count_offset: u64,
    ) {
        // SAFETY: by the caller.
        unsafe { list.ExecuteIndirect(&self.signature, MOST_GROUPS, records, 0, count, count_offset) };
    }

    /// Coalesced multi-draw execution (`LARP_MULTIDRAW_PROBE=1`): executes `count` consecutive
    /// `D3D12_DRAW_ARGUMENTS` records stored contiguously at `draws + offset` in one
    /// `ExecuteIndirect` call.
    ///
    /// # Safety
    /// `list` is recording with a compatible vertex-form pipeline bound; `draws` holds at least
    /// `count * 16` bytes from `offset` in the indirect-argument state.
    pub(crate) unsafe fn execute_batch(
        &self,
        list: &ID3D12GraphicsCommandList,
        count: u32,
        draws: &ID3D12Resource,
        offset: u64,
    ) {
        // SAFETY: by the caller.
        unsafe { list.ExecuteIndirect(&self.signature, count, draws, offset, None, 0) };
    }

    #[cfg(test)]
    /// [`Fixed::draw`] on a list with nothing of ours set: the list's topology and its
    /// vertex buffer 0 are ours after it.
    ///
    /// # Safety
    /// As [`Fixed::draw`].
    pub(crate) unsafe fn direct(&self, list: &ID3D12GraphicsCommandList, vertices: u32, groups: u32) {
        // SAFETY: by the caller.
        unsafe {
            list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            self.bind_groups(list);
            Self::draw(list, vertices, groups);
        }
    }

    #[cfg(test)]
    /// [`Fixed::execute`] on a list with nothing of ours set: the list's topology and its
    /// vertex buffer 0 are ours after it.
    ///
    /// # Safety
    /// As [`Fixed::execute`].
    pub(crate) unsafe fn indirect(
        &self,
        list: &ID3D12GraphicsCommandList,
        records: &ID3D12Resource,
        count: &ID3D12Resource,
        count_offset: u64,
    ) {
        // SAFETY: by the caller.
        unsafe {
            list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            self.bind_groups(list);
            self.execute(list, records, count, count_offset);
        }
    }
}

/// The host device's fixed buffers, made at the first ask; `None` if the host refused them
/// (said once: no vertex form is drawn then).
pub(crate) fn fixed() -> Option<&'static Fixed> {
    static FIXED: OnceLock<Option<Fixed>> = OnceLock::new();
    FIXED
        .get_or_init(|| {
            let host = crate::host::host()?;
            match Fixed::new(&host.device, in_card_memory()) {
                Ok(fixed) => {
                    if in_card_memory() {
                        tracing::info!(
                            in_the_cards_memory = fixed.card,
                            "meshvs: the group stream and the draw records (LARP_MESHVS_CARD=1)"
                        );
                    }
                    if !fixed.card {
                        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() };
                        crate::hostmem::committed(crate::hostmem::Pool::Diagnostics, &heap, &fixed.groups);
                    }
                    Some(fixed)
                }
                Err(e) => {
                    tracing::warn!(error = %e, "meshvs: the group stream was refused by the host, no vertex form is drawn");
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
    fn the_group_stream_counts_up() {
        let words = group_words();
        assert_eq!(words.len(), 65_536);
        assert!(words.iter().enumerate().all(|(i, &w)| w as usize == i));
    }

    /// Record k: the vertices, one instance, from vertex 0, from instance k; as many
    /// records as a call can have groups, in the layout of the host's draw arguments.
    #[test]
    fn the_records_start_at_their_group() {
        let words = record_words(384);
        assert_eq!(words.len(), 4 * 65_535);
        assert_eq!(size_of::<D3D12_DRAW_ARGUMENTS>(), 16);
        for k in [0usize, 1, 2, 383, 384, 40_000, 65_534] {
            // SAFETY: four words are a record.
            let record: D3D12_DRAW_ARGUMENTS = unsafe { std::ptr::read(words[4 * k..].as_ptr().cast()) };
            assert_eq!(
                (record.VertexCountPerInstance, record.InstanceCount, record.StartVertexLocation, record.StartInstanceLocation),
                (384, 1, 0, k as u32)
            );
        }
        assert_eq!(&record_words(6)[..8], &[6, 1, 0, 0, 6, 1, 0, 1]);
    }

    /// The layout names the translator's semantic, per instance, a word each.
    #[test]
    fn the_input_is_the_translators_group_word() {
        assert_eq!(&SEMANTIC[..SEMANTIC.len() - 1], larp_shader::emit::GROUP_SEMANTIC.as_bytes());
        assert_eq!(SEMANTIC.last(), Some(&0));
        let input = group_input();
        assert_eq!(input.Format, DXGI_FORMAT_R32_UINT);
        assert_eq!((input.InputSlot, input.AlignedByteOffset, input.InstanceDataStepRate), (0, 0, 1));
        assert_eq!(input.InputSlotClass, D3D12_INPUT_CLASSIFICATION_PER_INSTANCE_DATA);
    }
}

#[cfg(test)]
mod facts;
