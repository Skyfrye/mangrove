//! Command signatures: the record layout of indirect execution. Kept for
//! translating it later.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use crate::object::{
    self, COMMAND_SIGNATURE, E_INVALIDARG, HRESULT, Iid, Object, Table, This, guid,
};
use crate::resource::PAGEABLE_IIDS;

const SIGNATURE_IIDS: [Iid; 4] = [
    guid(
        0xc36a797c,
        0xec80,
        0x4f0a,
        [0x89, 0x85, 0xa7, 0xb2, 0x47, 0x50, 0x82, 0xd1],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

#[repr(C)]
pub(crate) struct Desc {
    stride: u32,
    count: u32,
    /// Each a type and up to three 32-bit fields.
    arguments: *const [u32; 4],
    nodes: u32,
}

#[repr(C)]
struct Signature {
    object: Object,
    stride: u32,
    arguments: Vec<[u32; 4]>,
}

/// Clears unused union words of `D3D12_INDIRECT_ARGUMENT_DESC` (`[kind, u1, u2, u3]`)
/// for argument types that carry no union payload (so uninitialized stack bytes
/// from the title's call to `CreateCommandSignature`, such as `0x7ffd` pointer
/// halves, are not logged as misleading argument fields).
fn sanitize_arg(mut arg: [u32; 4]) -> [u32; 4] {
    match arg[0] {
        // Draw, DrawIndexed, Dispatch, IndexBufferView, DispatchMesh, Xbox single-pass Dispatch.
        0 | 1 | 2 | 4 | 10 | 105 => {
            arg[1] = 0;
            arg[2] = 0;
            arg[3] = 0;
        }
        _ => {}
    }
    arg
}

/// Human-readable name for a `D3D12_INDIRECT_ARGUMENT_TYPE` (plus Xbox 105).
pub(crate) fn kind_name(kind: u32) -> &'static str {
    match kind {
        0 => "draw",
        1 => "draw_indexed",
        2 => "dispatch",
        3 => "vertex_buffer_view",
        4 => "index_buffer_view",
        5 => "constant",
        6 => "cbv",
        7 => "srv",
        8 => "uav",
        9 => "dispatch_rays",
        10 => "dispatch_mesh",
        105 => "dispatch_single",
        _ => "unknown",
    }
}

/// Device method.
pub(crate) extern "system" fn create(
    _: This,
    desc: *const Desc,
    _root: This,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    if desc.arguments.is_null() && desc.count > 0 {
        return E_INVALIDARG;
    }
    let arguments = if desc.count == 0 {
        Vec::new()
    } else {
        // SAFETY: the title passes `count` argument descriptions.
        unsafe { std::slice::from_raw_parts(desc.arguments, desc.count as usize) }
            .iter()
            .copied()
            .map(sanitize_arg)
            .collect()
    };
    tracing::debug!(stride = desc.stride, ?arguments, "command signature: created");
    let signature = Box::new(Signature {
        object: Object::new(&FUNCTIONS),
        stride: desc.stride,
        arguments,
    });
    object::hand_out(COMMAND_SIGNATURE, signature, iid, &SIGNATURE_IIDS, out)
}

/// A signature's record stride and arguments (type, then up to three
/// fields each).
pub(crate) fn layout<'a>(this: This) -> Option<(u32, &'a [[u32; 4]])> {
    if this.is_null() {
        return None;
    }
    // SAFETY: the title passes one of our signatures.
    let s = unsafe { &*this.cast::<Signature>() };
    Some((s.stride, &s.arguments))
}

extern "system" fn query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    let found = object::is(iid, &SIGNATURE_IIDS).then_some(this);
    object::answer(COMMAND_SIGNATURE, iid, found, out)
}
extern "system" fn release(this: This) -> u32 {
    object::release_boxed::<Signature>(this)
}

/// IUnknown 3, object 4, device child 1.
static FUNCTIONS: Table<24> = {
    let mut f = object::d3d12_object(object::missing_table::<COMMAND_SIGNATURE, 24>());
    f[0] = query as *const ();
    f[2] = release as *const ();
    f[7] = object::parent_device as *const (); // 0x38
    Table(f)
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_clears_uninitialized_union_words_for_payloadless_kinds() {
        assert_eq!(sanitize_arg([1, 32765, 1192585380, 32765]), [1, 0, 0, 0]);
        assert_eq!(sanitize_arg([10, 0, 1242195631, 32765]), [10, 0, 0, 0]);
        assert_eq!(sanitize_arg([105, 123, 456, 789]), [105, 0, 0, 0]);
        // Constant (5) keeps its root parameter / offset / count words.
        assert_eq!(sanitize_arg([5, 2, 4, 8]), [5, 2, 4, 8]);
        assert_eq!(kind_name(1), "draw_indexed");
        assert_eq!(kind_name(10), "dispatch_mesh");
    }
}
