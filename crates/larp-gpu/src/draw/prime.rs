//! What the title set on a list, kept apart from any host list: for a list
//! whose calls are recorded later, in pieces on other threads
//! (`crate::list` `defer`, `LARP_DEFER=1`). Each piece is recorded into a
//! host list of its own, from a draw state given what the title had set
//! where the piece begins ([`State::prime`]), as a list cut at a wait
//! continues on a new host list ([`State::replay`]).
//!
//! Only what the title sets is kept: the pipeline, heaps, root arguments
//! and the descriptions of the tables bound (`crate::tablefill`: a thread's
//! note of its own fill is read when the title binds, not later), the
//! input buffers, the targets as the views their handles named when they
//! were set, the fixed-function state, the quad mask and the list's upload
//! blocks. What the host list was given and what a bind found are not:
//! a piece's state finds them again.

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D12::D3D12_VIEWPORT;

use super::{IndexView, Root, SlotTable, State, UploadBlock, VertexView, clear_used, set};
use crate::descriptor::RtvRecord;
use crate::host::HostList;
use crate::tablefill::Described;

#[derive(Clone, Default)]
pub(crate) struct Prime {
    pipeline: usize,
    heaps: [usize; 2],
    graphics: Vec<Root>,
    compute: Vec<Root>,
    /// Graphics, compute: by root parameter, the table bound there last and
    /// what describes it (`SlotTable`).
    tables: [Vec<(u64, Described)>; 2],
    vertex: [VertexView; 32],
    index: IndexView,
    topology: u32,
    topology_set: bool,
    target_handles: Vec<u64>,
    depth_handle: u64,
    targets_set: bool,
    target_views: Vec<RtvRecord>,
    depth_view: Option<RtvRecord>,
    viewports: Vec<D3D12_VIEWPORT>,
    scissors: Vec<RECT>,
    blend: Option<[f32; 4]>,
    stencil: Option<u32>,
    depth_bounds: Option<[f32; 2]>,
    quad_mask: Option<u64>,
    upload_blocks: Vec<(u64, u64)>,
}

impl Prime {
    fn roots(&mut self, compute: bool) -> &mut Vec<Root> {
        if compute { &mut self.compute } else { &mut self.graphics }
    }

    pub(crate) fn set_pipeline(&mut self, pipeline: usize) {
        self.pipeline = pipeline;
        self.quad_mask = None;
    }

    pub(crate) fn set_quad_mask(&mut self, mask: u64) {
        self.quad_mask = Some(mask);
    }

    /// The pipeline and the quad mask the title had set (`crate::list`
    /// `defer`, `LARP_DEPTH_SORT`).
    pub(crate) fn pipeline_and_quad_mask(&self) -> (usize, Option<u64>) {
        (self.pipeline, self.quad_mask)
    }

    pub(crate) fn set_heaps(&mut self, heaps: [usize; 2]) {
        self.heaps = heaps;
    }

    /// As [`State::set_table_noted`] keeps it.
    pub(crate) fn set_table(&mut self, compute: bool, slot: u32, handle: u64, noted: Option<u64>) {
        let tables = &mut self.tables[usize::from(compute)];
        let s = slot as usize;
        if tables.len() <= s {
            tables.resize(s + 1, (0, Described::None));
        }
        let at = &mut tables[s];
        if let Some(layout) = noted {
            *at = (handle, Described::Transient(layout));
        } else if at.0 != handle || at.1 == Described::None {
            *at = (handle, crate::tablefill::unfilled(handle));
        }
        set(self.roots(compute), slot, Root::Table(handle));
    }

    pub(crate) fn set_view(&mut self, compute: bool, slot: u32, address: u64, size: u64) {
        set(self.roots(compute), slot, Root::View(address, size));
    }

    pub(crate) fn set_constants(&mut self, compute: bool, slot: u32, values: &[u32], offset: u32) {
        let roots = self.roots(compute);
        let s = slot as usize;
        if !matches!(roots.get(s), Some(Root::Constants(_))) {
            set(roots, slot, Root::Constants(Vec::new()));
        }
        if let Root::Constants(c) = &mut roots[s] {
            let end = offset as usize + values.len();
            if c.len() < end {
                c.resize(end, 0);
            }
            c[offset as usize..end].copy_from_slice(values);
        }
    }

    pub(crate) fn set_vertex_buffers(&mut self, start: u32, views: &[VertexView]) {
        for (i, v) in views.iter().enumerate() {
            if let Some(slot) = self.vertex.get_mut(start as usize + i) {
                *slot = *v;
            }
        }
    }

    pub(crate) fn clear_vertex_buffers(&mut self, start: u32, count: u32) {
        for slot in self.vertex.iter_mut().skip(start as usize).take(count as usize) {
            *slot = VertexView::default();
        }
    }

    pub(crate) fn set_index_buffer(&mut self, view: Option<&IndexView>) {
        self.index = view.copied().unwrap_or_default();
    }

    pub(crate) fn set_topology(&mut self, topology: u32) {
        self.topology = topology;
        self.topology_set = true;
    }

    pub(crate) fn set_targets(&mut self, handles: &[u64], depth: u64, views: &[RtvRecord], depth_view: Option<RtvRecord>) {
        if crate::host::host().is_none() {
            return;
        }
        self.target_handles.clear();
        self.target_handles.extend_from_slice(handles);
        self.depth_handle = depth;
        self.targets_set = true;
        self.target_views.clear();
        self.target_views.extend_from_slice(views);
        self.depth_view = depth_view;
    }

    pub(crate) fn set_viewports(&mut self, viewports: &[D3D12_VIEWPORT]) {
        self.viewports.clear();
        self.viewports.extend_from_slice(viewports);
    }

    pub(crate) fn set_scissors(&mut self, rects: &[RECT]) {
        self.scissors.clear();
        self.scissors.extend_from_slice(rects);
    }

    pub(crate) fn set_blend_factor(&mut self, factor: Option<&[f32; 4]>) {
        self.blend = factor.copied();
    }

    pub(crate) fn set_stencil_ref(&mut self, reference: u32) {
        self.stencil = Some(reference);
    }

    pub(crate) fn set_depth_bounds(&mut self, min: f32, max: f32) {
        self.depth_bounds = Some([min, max]);
    }
}

impl State {
    /// What the title has set on the list so far ([`Prime`]).
    pub(crate) fn title_set(&self) -> Prime {
        let tables = |slots: &Vec<SlotTable>| slots.iter().map(|s| (s.table, s.described)).collect();
        Prime {
            pipeline: self.pipeline,
            heaps: self.heaps,
            graphics: self.graphics.clone(),
            compute: self.compute.clone(),
            tables: [tables(&self.table_slots[0]), tables(&self.table_slots[1])],
            vertex: self.vertex,
            index: self.index,
            topology: self.topology,
            topology_set: self.topology_set,
            target_handles: self.target_handles.clone(),
            depth_handle: self.depth_handle,
            targets_set: self.targets_set,
            target_views: self.target_views.clone(),
            depth_view: self.depth_view,
            viewports: self.viewports.clone(),
            scissors: self.scissors.clone(),
            blend: self.blend,
            stencil: self.stencil,
            depth_bounds: self.depth_bounds,
            quad_mask: self.quad_mask,
            upload_blocks: self.upload_blocks.iter().map(|b| (b.start, b.len)).collect(),
        }
    }

    /// A cleared state (`State::clear`, a spare one) takes what the title had
    /// set where a piece of its list begins, and `list`, the new host list the
    /// piece records into, is given it as after a cut ([`State::replay`]).
    pub(crate) fn prime(&mut self, p: &Prime, list: &HostList) {
        crate::cardzones::own(list, crate::cardzones::START);
        self.pipeline = p.pipeline;
        self.heaps = p.heaps;
        self.graphics.clone_from(&p.graphics);
        self.compute.clone_from(&p.compute);
        let used = clear_used();
        for (slots, tables) in self.table_slots.iter_mut().zip(&p.tables) {
            slots.iter_mut().filter(|s| !used || s.set()).for_each(SlotTable::forget);
            if slots.len() < tables.len() {
                slots.resize_with(tables.len(), SlotTable::default);
            }
            for (slot, &(table, described)) in slots.iter_mut().zip(tables) {
                // (A slot with nothing bound stays as forgotten: no look at its list.)
                if used && table == 0 && described == Described::None {
                    continue;
                }
                (slot.table, slot.described, slot.built.made, slot.built.prior) = (table, described, false, false);
            }
        }
        self.vertex = p.vertex;
        self.index = p.index;
        self.topology = p.topology;
        self.topology_set = p.topology_set;
        self.target_handles.clone_from(&p.target_handles);
        self.depth_handle = p.depth_handle;
        self.targets_set = p.targets_set;
        self.target_views.clone_from(&p.target_views);
        self.depth_view = p.depth_view;
        self.viewports.clone_from(&p.viewports);
        self.scissors.clone_from(&p.scissors);
        self.blend = p.blend;
        self.stencil = p.stencil;
        self.depth_bounds = p.depth_bounds;
        self.quad_mask = p.quad_mask;
        self.quad_classed = None;
        self.upload_blocks.clear();
        self.upload_blocks.extend(p.upload_blocks.iter().map(|&(start, len)| UploadBlock { start, len, copy: None }));
        self.set_again(list);
    }
}
