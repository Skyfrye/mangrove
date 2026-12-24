// The layer's use of D3D12 Memory Allocator (D3D12MemAlloc.h, D3D12MemAlloc.cpp: AMD's, v3.3.0, as
// released but for two additions, `Pool::LarpSortBlocksByFreeSize` and `LarpGiveBack`; LICENSE.txt, NOTICES.txt), as C functions for
// `larp_gpu::texheap`.
//
// A texture is placed in a piece of a heap of one of three pools of the allocator's: by what the heap
// may hold (textures that are targets, and those that are not: as the lowest heap tier wants them),
// and the textures placed on 4 KiB apart from the others (below).
// The pools have a fixed heap size. That is what keeps the allocator's own budget rule out: in its
// default pools, and in a pool that sizes its heaps itself, an allocation made while the process is
// over the system's budget gets a heap of its own before the heaps there are looked at
// (`CalcAllocationParams`, `AllocateMemory`), so their free space is never taken again and every
// texture is a heap. A pool with a fixed heap size has no such path. Whether a pool may make a heap
// is the caller's word (`grow`).
//
// A small texture is placed on 4 KiB where the host allows it (`on_4k`): at the default alignment
// every texture takes a multiple of 64 KiB, and most streamed textures are smaller than that. The
// allocator asks for it only on its own `CreateResource` path, which would own the texture; here
// the caller's `AllocateMemory` is given the sizes the device answers. These textures have heaps of
// their own: tens of thousands of pieces of a few KiB, taken and given back among pieces of
// megabytes, leave free space in which no large texture fits, and a heap is then made for one with
// hundreds of megabytes free (a drive as a Series S: 12 heaps made so with 600 to 870 MB free).
//
// The piece is the texture's private data, so it goes back to the allocator when the host destroys
// the texture, whoever held it last.
#include "D3D12MemAlloc.h"
#include <atomic>
#include <cstring>
#include <mutex>
#include <shared_mutex>
#include <unordered_map>

// {5C2E8E1B-93F4-4B0C-A6D1-3E7F0B2A9C44}
static const GUID PIECE = { 0x5c2e8e1b, 0x93f4, 0x4b0c, { 0xa6, 0xd1, 0x3e, 0x7f, 0x0b, 0x2a, 0x9c, 0x44 } };

struct Heaps {
    D3D12MA::Allocator* allocator;
    // [0] textures that are no targets, [1] targets, [2] textures placed on 4 KiB (no targets).
    D3D12MA::Pool* pools[3];
    UINT64 block;
};

static D3D12_HEAP_FLAGS holds(int target) {
    return target ? D3D12_HEAP_FLAG_ALLOW_ONLY_RT_DS_TEXTURES : D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES;
}

// The allocator and its pools of heaps of `block` bytes.
extern "C" HRESULT larp_d3d12ma_create(ID3D12Device* device, IDXGIAdapter* adapter, UINT64 block, Heaps** heaps) {
    *heaps = nullptr;
    D3D12MA::ALLOCATOR_DESC desc = {};
    desc.pDevice = device;
    desc.pAdapter = adapter;
    // A heap is not zeroed at its making: a piece holds what the texture before it held anyway.
    desc.Flags = D3D12MA::ALLOCATOR_FLAG_DEFAULT_POOLS_NOT_ZEROED;
    Heaps made = {};
    made.block = block;
    HRESULT hr = D3D12MA::CreateAllocator(&desc, &made.allocator);
    for (int i = 0; SUCCEEDED(hr) && i < 3; ++i) {
        D3D12MA::POOL_DESC pool = {};
        pool.HeapProperties.Type = D3D12_HEAP_TYPE_DEFAULT;
        pool.HeapFlags = holds(i == 1) | D3D12MA_RECOMMENDED_HEAP_FLAGS;
        pool.BlockSize = block;
        hr = made.allocator->CreatePool(&pool, &made.pools[i]);
    }
    if (FAILED(hr)) {
        for (D3D12MA::Pool* pool : made.pools)
            if (pool) pool->Release();
        if (made.allocator) made.allocator->Release();
        return hr;
    }
    *heaps = new Heaps(made);
    return S_OK;
}

// What a description takes, asked of the device once per description: a placed texture asked it two
// or three times (at the default alignment, on 4 KiB), every time one was made. The device's answer
// for a description does not change. Answers the device refused are not kept; past `INFO_KEPT`
// descriptions the cache starts again. Port of vodka a3afc7a, GPL-3.0.
struct InfoKey {
    UINT64 words[6];
    bool operator==(const InfoKey& other) const { return std::memcmp(words, other.words, sizeof words) == 0; }
};

struct InfoKeyHash {
    size_t operator()(const InfoKey& key) const {
        UINT64 h = 0xcbf29ce484222325ull;
        for (UINT64 w : key.words) {
            h ^= w;
            h *= 0x100000001b3ull;
            h ^= h >> 29;
        }
        return static_cast<size_t>(h);
    }
};

// A description as a key: every field, no padding.
static InfoKey key_of(const D3D12_RESOURCE_DESC* d) {
    InfoKey k;
    k.words[0] = static_cast<UINT64>(d->Dimension) | static_cast<UINT64>(d->Layout) << 32;
    k.words[1] = d->Alignment;
    k.words[2] = d->Width;
    k.words[3] = static_cast<UINT64>(d->Height) | static_cast<UINT64>(d->DepthOrArraySize) << 32 |
                 static_cast<UINT64>(d->MipLevels) << 48;
    k.words[4] = static_cast<UINT64>(d->Format) | static_cast<UINT64>(d->Flags) << 32;
    k.words[5] = static_cast<UINT64>(d->SampleDesc.Count) | static_cast<UINT64>(d->SampleDesc.Quality) << 32;
    return k;
}

static const size_t INFO_KEPT = 16384;
static std::shared_mutex INFO_LOCK;
static std::unordered_map<InfoKey, D3D12_RESOURCE_ALLOCATION_INFO, InfoKeyHash>* INFOS = nullptr;

static D3D12_RESOURCE_ALLOCATION_INFO allocation_info(ID3D12Device* device, const D3D12_RESOURCE_DESC* desc) {
    const InfoKey key = key_of(desc);
    {
        std::shared_lock<std::shared_mutex> read(INFO_LOCK);
        if (INFOS) {
            auto found = INFOS->find(key);
            if (found != INFOS->end()) return found->second;
        }
    }
    const D3D12_RESOURCE_ALLOCATION_INFO info = device->GetResourceAllocationInfo(0, 1, desc);
    if (info.SizeInBytes == UINT64_MAX) return info;
    try {
        std::unique_lock<std::shared_mutex> write(INFO_LOCK);
        if (!INFOS) INFOS = new std::unordered_map<InfoKey, D3D12_RESOURCE_ALLOCATION_INFO, InfoKeyHash>();
        if (INFOS->size() >= INFO_KEPT) INFOS->clear();
        INFOS->emplace(key, info);
    } catch (...) {
        // Not kept: asked again next time.
    }
    return info;
}

// The most a texture takes at the default alignment for the small alignment to be asked for it.
// The host allows 4 KiB for a texture whose most detailed level is 64 KiB at most, and such a
// texture with all its levels takes under 128 KiB; the device says whether one asked is allowed.
static const UINT64 SMALL_MOST = 128 << 10;

// What `desc` takes placed on 4 KiB, where that is allowed and is less than `whole` (what it takes
// at the default alignment): `desc` then names that alignment, as the placed texture's description
// must. Not for a target (the host allows those only the default) nor a texture of several samples.
// A host that cannot place on 4 KiB answers with the default alignment, with a size made larger so
// that it can align the texture itself (vkd3d-proton, where the driver wants more), or with no
// size: each leaves `desc` as it was.
static bool on_4k(ID3D12Device* device, D3D12_RESOURCE_DESC* desc, D3D12_RESOURCE_ALLOCATION_INFO* whole) {
    if (whole->SizeInBytes > SMALL_MOST || desc->Alignment != 0 || desc->SampleDesc.Count != 1 ||
        desc->Layout != D3D12_TEXTURE_LAYOUT_UNKNOWN || desc->Dimension == D3D12_RESOURCE_DIMENSION_BUFFER ||
        (desc->Flags & (D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL)))
        return false;
    desc->Alignment = D3D12_SMALL_RESOURCE_PLACEMENT_ALIGNMENT;
    const D3D12_RESOURCE_ALLOCATION_INFO on = allocation_info(device, desc);
    if (on.SizeInBytes != UINT64_MAX && on.Alignment == D3D12_SMALL_RESOURCE_PLACEMENT_ALIGNMENT &&
        on.SizeInBytes < whole->SizeInBytes) {
        *whole = on;
        return true;
    }
    desc->Alignment = 0;
    return false;
}

// A texture of `desc` in `state`, placed in a piece of `info`'s size and alignment (what the device
// answered for `desc`) of a heap, of the pool of the textures on 4 KiB with `on_small`; `how` as
// `larp_d3d12ma_texture`'s, without the 4.
static HRESULT place(Heaps* heaps, ID3D12Device* device, const D3D12_RESOURCE_DESC* desc,
                     const D3D12_RESOURCE_ALLOCATION_INFO* info, bool on_small, D3D12_RESOURCE_STATES state, BOOL grow,
                     ID3D12Resource** texture, UINT32* how) {
    *texture = nullptr;
    *how = 0;
    const int target = (desc->Flags & (D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL)) != 0;
    D3D12MA::Allocation* piece = nullptr;
    HRESULT hr;
    if (info->SizeInBytes > heaps->block) {
        D3D12MA::ALLOCATION_DESC own = {};
        own.HeapType = D3D12_HEAP_TYPE_DEFAULT;
        own.ExtraHeapFlags = holds(target);
        own.Flags = D3D12MA::ALLOCATION_FLAG_COMMITTED;
        hr = heaps->allocator->AllocateMemory(&own, info, &piece);
        *how = 2;
    } else {
        D3D12MA::ALLOCATION_DESC in = {};
        in.CustomPool = heaps->pools[on_small ? 2 : target];
        in.Flags = grow ? D3D12MA::ALLOCATION_FLAG_NONE : D3D12MA::ALLOCATION_FLAG_NEVER_ALLOCATE;
        hr = heaps->allocator->AllocateMemory(&in, info, &piece);
        if (FAILED(hr) && !grow) {
            in.Flags = D3D12MA::ALLOCATION_FLAG_NONE;
            hr = heaps->allocator->AllocateMemory(&in, info, &piece);
            *how = 1;
        }
    }
    if (FAILED(hr)) return hr;
    hr = device->CreatePlacedResource(piece->GetHeap(), piece->GetOffset(), desc, state, nullptr, IID_PPV_ARGS(texture));
    if (SUCCEEDED(hr)) hr = (*texture)->SetPrivateDataInterface(PIECE, piece);
    // The texture holds the piece now; where it does not, this gives the piece back.
    piece->Release();
    if (FAILED(hr) && *texture) {
        (*texture)->Release();
        *texture = nullptr;
    }
    return hr;
}

// A texture of `asked` in `state`, placed in a piece of a heap; `bytes` is the piece's size. With
// `grow` its pool may make a heap for it; without, it is placed in the heaps there are, and only
// where none has room is a heap made all the same (`how` 1: the texture is needed). A texture
// larger than a heap gets a heap of its own (`how` 2). `how` has 4 added for a texture placed on
// 4 KiB, and `saved` is what that took less than the default alignment would have. A texture the
// device said it places on 4 KiB and then does not is placed at the default alignment.
extern "C" HRESULT larp_d3d12ma_texture(Heaps* heaps, ID3D12Device* device, const D3D12_RESOURCE_DESC* asked,
                                           D3D12_RESOURCE_STATES state, BOOL grow, ID3D12Resource** texture,
                                           UINT64* bytes, UINT32* how, UINT64* saved) {
    *texture = nullptr;
    *how = 0;
    *saved = 0;
    D3D12_RESOURCE_DESC desc = *asked;
    const D3D12_RESOURCE_ALLOCATION_INFO whole = allocation_info(device, &desc);
    if (whole.SizeInBytes == UINT64_MAX) return E_INVALIDARG;
    D3D12_RESOURCE_ALLOCATION_INFO info = whole;
    if (on_4k(device, &desc, &info)) {
        *bytes = info.SizeInBytes;
        if (SUCCEEDED(place(heaps, device, &desc, &info, true, state, grow, texture, how))) {
            *how += 4;
            *saved = whole.SizeInBytes - info.SizeInBytes;
            return S_OK;
        }
        desc.Alignment = 0;
    }
    *bytes = whole.SizeInBytes;
    return place(heaps, device, &desc, &whole, false, state, grow, texture, how);
}

namespace D3D12MA { extern std::atomic<bool> LarpGiveBack; extern std::atomic<bool> LarpMissedLookup; extern std::atomic<UINT64> LarpKeepEmptyBytes; }

// `LARP_KEEP_EMPTY_HEAPS=1` (`texheap.rs`): in give-back mode, empty heaps are kept up to `bytes` (0: none).
extern "C" void larp_d3d12ma_keep_empty(UINT64 bytes) {
    D3D12MA::LarpKeepEmptyBytes.store(bytes, std::memory_order_relaxed);
}

// `LARP_TLSF_MISSED_LOOKUP=1` (`texheap.rs`): a missed free-list lookup no longer restarts the worst-case walk.
extern "C" void larp_d3d12ma_missed_lookup(int on) {
    D3D12MA::LarpMissedLookup.store(on != 0, std::memory_order_relaxed);
}

// The layer's give-back mode (`larp_gpu::cardmem` `give_back`) begins (`on` not 0) or ends: while it runs a heap
// that empties is let go at once, as when the process is over the system's budget, with no empty one kept.
extern "C" void larp_d3d12ma_give_back(int on) {
    D3D12MA::LarpGiveBack.store(on != 0, std::memory_order_relaxed);
}

// The bytes of the allocator's heaps of the card's own memory, and those of them in pieces taken (the
// allocator's own counts; no pass over its heaps).
extern "C" void larp_d3d12ma_bytes(Heaps* heaps, UINT64* all, UINT64* taken) {
    D3D12MA::Budget own = {};
    heaps->allocator->GetBudget(&own, nullptr);
    *all = own.Stats.BlockBytes;
    *taken = own.Stats.AllocationBytes;
}

// The pools' heaps: their count and bytes (a pass over them, for a line said now and then). What
// `larp_d3d12ma_bytes` counts beyond these bytes is in heaps of one texture.
extern "C" void larp_d3d12ma_blocks(Heaps* heaps, UINT64* count, UINT64* bytes) {
    *count = 0;
    *bytes = 0;
    for (D3D12MA::Pool* pool : heaps->pools) {
        D3D12MA::Statistics s = {};
        pool->GetStatistics(&s);
        *count += s.BlockCount;
        *bytes += s.BlockBytes;
    }
}

// Compaction of the pools' heaps (`larp_gpu::texevents::compact`, `LARP_TEXHEAP_COMPACT=1`): a port of part 1 of
// larpcity/larp PR #5238 (Dilim0n, "incremental texheap compaction"), adapted. A heap goes back to the system only
// when it is empty, and a few live textures in an otherwise empty heap keep all of it: they are copied into the free
// space of the other heaps and the copy shown in their place, and the heap empties.

// The heap `texture` (one of `larp_d3d12ma_texture`'s or `larp_d3d12ma_relocate`'s) was cut from: 0 for a texture
// that is not the allocator's. The piece is the texture's private data.
extern "C" UINT64 larp_d3d12ma_heap_of(ID3D12Resource* texture) {
    D3D12MA::Allocation* piece = nullptr;
    UINT size = sizeof(piece);
    if (FAILED(texture->GetPrivateData(PIECE, &size, &piece)) || !piece || size != sizeof(piece)) return 0;
    const UINT64 heap = reinterpret_cast<UINT64>(piece->GetHeap());
    // (GetPrivateData took a reference for us.)
    piece->Release();
    return heap;
}

// A texture of `desc` (the description of the texture it replaces, with that texture's placement alignment: 4 KiB
// for one of the pool of small textures, so the two take the same bytes and `CopyResource` copies one into the
// other) in `state`, placed in a heap there is of its pool other than `avoid` (the heap being emptied): never a heap
// made for it (`NEVER_ALLOCATE`), and the fullest heap with room first (`STRATEGY_MIN_MEMORY`; the allocator looks
// at its heaps from the least free). E_FAIL where the only room was in `avoid`. Not for targets.
extern "C" HRESULT larp_d3d12ma_relocate(Heaps* heaps, ID3D12Device* device, const D3D12_RESOURCE_DESC* desc,
                                          D3D12_RESOURCE_STATES state, UINT64 avoid, ID3D12Resource** texture,
                                          UINT64* bytes, UINT64* heap) {
    *texture = nullptr;
    *bytes = 0;
    *heap = 0;
    if (desc->Flags & (D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL))
        return E_INVALIDARG;
    const D3D12_RESOURCE_ALLOCATION_INFO info = allocation_info(device, desc);
    if (info.SizeInBytes == UINT64_MAX || info.SizeInBytes > heaps->block) return E_INVALIDARG;
    const bool on_small = desc->Alignment == D3D12_SMALL_RESOURCE_PLACEMENT_ALIGNMENT;
    if (on_small && info.Alignment != D3D12_SMALL_RESOURCE_PLACEMENT_ALIGNMENT) return E_INVALIDARG;
    D3D12MA::ALLOCATION_DESC in = {};
    in.CustomPool = heaps->pools[on_small ? 2 : 0];
    in.Flags = (D3D12MA::ALLOCATION_FLAGS)(D3D12MA::ALLOCATION_FLAG_NEVER_ALLOCATE | D3D12MA::ALLOCATION_FLAG_STRATEGY_MIN_MEMORY);
    D3D12MA::Allocation* piece = nullptr;
    HRESULT hr = heaps->allocator->AllocateMemory(&in, &info, &piece);
    if (FAILED(hr)) return hr;
    ID3D12Heap* const got = piece->GetHeap();
    if (!got || reinterpret_cast<UINT64>(got) == avoid) {
        piece->Release();
        return E_FAIL;
    }
    hr = device->CreatePlacedResource(got, piece->GetOffset(), desc, state, nullptr, IID_PPV_ARGS(texture));
    if (SUCCEEDED(hr)) hr = (*texture)->SetPrivateDataInterface(PIECE, piece);
    // The texture holds the piece now; where it does not, this gives the piece back.
    piece->Release();
    if (FAILED(hr)) {
        if (*texture) (*texture)->Release();
        *texture = nullptr;
        return hr;
    }
    *bytes = info.SizeInBytes;
    *heap = reinterpret_cast<UINT64>(got);
    return S_OK;
}

// The heaps of the pools of textures that are no targets and of those on 4 KiB, sorted by their free space, least
// first: the order the allocator looks at them in for a piece, which it keeps only roughly (one swap at each free).
// Before a batch of `larp_d3d12ma_relocate`: the heap being emptied, the one with the most free space, is then looked
// at last, and the copies go to it only where no other heap has room.
extern "C" void larp_d3d12ma_sort(Heaps* heaps) {
    heaps->pools[0]->LarpSortBlocksByFreeSize();
    heaps->pools[2]->LarpSortBlocksByFreeSize();
}

// Per pool ([0] textures that are no targets, [1] targets, [2] textures on 4 KiB): its heaps, their bytes, and the
// bytes of the pieces taken in them (a pass over the heaps: for a decision now and then, not a texture).
extern "C" void larp_d3d12ma_pool_stats(Heaps* heaps, UINT64* blocks, UINT64* block_bytes, UINT64* taken) {
    for (int i = 0; i < 3; ++i) {
        D3D12MA::Statistics s = {};
        heaps->pools[i]->GetStatistics(&s);
        blocks[i] = s.BlockCount;
        block_bytes[i] = s.BlockBytes;
        taken[i] = s.AllocationBytes;
    }
}
