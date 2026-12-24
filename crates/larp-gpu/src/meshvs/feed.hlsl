// The two passes of crate::meshvs::feed: from a list of mesh calls, the index data of their
// groups and one indexed draw record a call. Compiled by the system's compiler (cs_5_1).

// What one command of the first pass sets: its first job and how many it has.
cbuffer Run : register(b0) {
    uint first;
    uint here;
};
cbuffer Step : register(b1) {
    // The view heap slot of the title memory the card reads in place, the null slot that
    // ends the title's slots, and the groups the index data has room for.
    uint heap_view;
    uint null_slot;
    uint room;
    // Whether the index data begins anew at its front (else behind the groups of the step before),
    // and the groups the whole of it holds.
    uint fresh;
    uint whole;
};
// A job is eight words: the table words of the mesh's view, of the offsets buffer's and of
// the constants' (0 where the call needs none), the call's constant, flags, and its group
// count (DIRECT) or where `counts` holds it.
ByteAddressBuffer jobs : register(t0);
ByteAddressBuffer counts : register(t1);
ByteAddressBuffer shifts : register(t2);
// The counters of the step before (`state`'s words).
ByteAddressBuffer before_this : register(t3);
ByteAddressBuffer raws[] : register(t0, space1);
Buffer<float4> typed[] : register(t0, space2);
// The groups asked for; the second pass's dispatch (x: the groups there are); the calls
// there was no room for; the step's number; its calls; where its groups begin in the index data.
RWByteAddressBuffer state : register(u0);
RWByteAddressBuffer records : register(u1);
// Of each group with index data: its job (high half) and its number in the call.
RWByteAddressBuffer owners : register(u2);
RWByteAddressBuffer corners : register(u3);
#if PACK
// Of each group with index data, what the look-up found: its mesh's view, the byte its
// triangles begin at, and vertices - 1, triangles - 1 (7 bits each), copies (8), whether it is
// its call's last and whether the call is packed.
RWByteAddressBuffer found : register(u4);
// The most groups a packed call has: a group adds up what those before it have.
static const uint PACKED = 256;
#endif

static const uint DIRECT = 1;
static const uint INSTANCED = 2;
static const uint FOLLOWS = 4;
// (Set in front of this source: SLOTS, the triangle slots of a group's index data, 128; PACK, 1
// if the groups of a call stand without their empty slots, with a pass more.)
static const uint MOST = 128;

[numthreads(64, 1, 1)]
void gather(uint3 id : SV_DispatchThreadID) {
    if (id.x < here) {
        uint job = first + id.x;
        uint2 asked = jobs.Load2(job * 32 + 16);
        bool direct = (asked.x & DIRECT) != 0;
        uint held = counts.Load(direct ? 0 : asked.y);
        uint n = direct ? asked.y : held;
        // (more groups than a call may have: a record the title has not filled)
        n = n > 65535 ? 0 : n;
        uint start, was;
        // (every lane works out the same number)
        uint base = fresh != 0 ? 0 : before_this.Load(28) + before_this.Load(4);
        state.Store(28, base);
        uint most = min(room, whole - min(base, whole));
        state.InterlockedAdd(24, 1, was);
        state.InterlockedAdd(0, n, start);
        // (no sum that could run over: `start` counts the groups of refused calls too)
        if (n != 0 && (start > most || n > most - start)) {
            state.InterlockedAdd(16, 1, was);
            start = 0;
            n = 0;
        }
        [loop] for (uint g = 0; g < n; g++) {
            owners.Store(4 * (start + g), job << 16 | g);
        }
        if (n != 0) {
            state.InterlockedMax(4, start + n, was);
#if PACK
            state.InterlockedMax(32, (start + n + 63) / 64, was);
#endif
        }
        records.Store4(job * 20, uint4(n * 3 * SLOTS, 1, (base + start) * 3 * SLOTS, 0));
        records.Store(job * 20 + 16, 0);
    }
}

// A table's word as a view's slot and where its bytes begin there
// (larp_shader::emit::SLOT_TABLES, SLOT_SHIFTS).
uint2 place(uint word) {
    bool in_place = word >> 31 != 0;
    uint shift = shifts.Load(in_place ? 0 : 4 * min(word, 2097151u));
    return in_place ? uint2(heap_view, word << 4) : uint2(min(word, 999999u), shift);
}

uint read(uint2 view, uint at) {
    uint sum = view.y + at;
    return raws[NonUniformResourceIndex(view.x)].Load(min(sum < view.y ? at : sum, 0x7fffffc0u) & ~3u);
}

// What a group draws.
struct Look {
    uint2 mesh;
    uint list;
    uint vertices;
    uint triangles;
    uint copies;
};

// Which meshlet group g of a job draws, and how many copies of it.
Look look(uint job, uint g) {
    uint4 words = jobs.Load4(job * 32);
    uint flags = jobs.Load(job * 32 + 16);
    uint c = words.w;
    Look l;
    l.mesh = place(words.x);
    uint meshlets = read(l.mesh, 0) & 0x1ffff;
    uint shift = c >> 29;
    uint number = g << shift;
    l.copies = 1;
    uint chosen = 0xffffffff;
    if ((c & 0x08000000) != 0) {
        uint word = read(place(words.y), c << 2 & 0x1ffffffc);
        uint count = word >> 15;
        if (shift != 0) {
            uint end = min(number + (1u << shift), count);
            l.copies = end > number ? end - number : 0;
        }
        if ((flags & FOLLOWS) != 0 && (word & 0x7fff) != 0x7fff) {
            uint element = (word & 0x7fff) * 16 + (shift != 0 ? min(number, count - 1) : number);
            uint slot = min(read(place(words.z), 0x7f8) & 0x07ffffff, null_slot);
            chosen = asuint(typed[NonUniformResourceIndex(slot)].Load(min(element, 134217727u)).x);
        }
    } else if ((c & 0x10000000) != 0 && (flags & FOLLOWS) != 0) {
        uint element = (c >> 6 & 0x1ffff0) + number;
        chosen = asuint(typed[NonUniformResourceIndex(c & 0x3ff)].Load(min(element, 134217727u)).x);
    }
    uint meshlet = chosen & 0xffff;
    if (chosen >> 31 != 0) {
        meshlet = (flags & INSTANCED) != 0 ? number % max(meshlets, 1u) : number;
    }
    meshlet = meshlet < meshlets ? meshlet : 0;

    uint2 record = uint2(read(l.mesh, 16 * meshlet + 12), read(l.mesh, 16 * meshlet + 16));
    l.vertices = (record.x & 127) + 1;
    l.triangles = (record.x >> 7 & 127) + 1;
    l.list = 16 * meshlets + 12 + 4 * ((record.x << 1 & 0x10000) | record.y >> 16);
    return l;
}

// The triangles a group draws.
uint drawn(Look l) {
    return min(l.copies * l.triangles, MOST);
}

// The corners of its triangle t (below `drawn`). One that names a vertex the group has not is,
// like an empty slot, the group's corner 0 three times: no area, and no vertex of its own.
uint3 triangle_of(Look l, uint t, uint none) {
    uint copy = t / l.triangles;
    uint word = read(l.mesh, l.list + 4 * (t - copy * l.triangles));
    uint3 corner = (uint3(word, word >> 7, word >> 14) & 127) + copy * l.vertices;
    bool there = max(corner.x, max(corner.y, corner.z)) < l.copies * l.vertices;
    return none | (there ? corner : 0);
}

#if PACK
Look from(uint4 f) {
    Look l;
    l.mesh = f.xy;
    l.list = f.z;
    l.vertices = (f.w & 127) + 1;
    l.triangles = (f.w >> 7 & 127) + 1;
    l.copies = f.w >> 14 & 255;
    return l;
}

[numthreads(64, 1, 1)]
void look_up(uint3 id : SV_DispatchThreadID) {
    if (id.x < state.Load(4)) {
        uint owner = owners.Load(4 * id.x);
        uint job = owner >> 16;
        uint g = owner & 0xffff;
        Look l = look(job, g);
        // (the record still says what the first pass wrote: the groups of the whole call)
        uint groups = records.Load(job * 20) / (3 * SLOTS);
        uint last = g + 1 == groups ? 1 : 0;
        uint packs = groups <= PACKED ? 1 : 0;
        found.Store4(16 * id.x, uint4(l.mesh, l.list, (l.vertices - 1) | (l.triangles - 1) << 7 | l.copies << 14 | last << 22 | packs << 23));
    }
}

groupshared uint ahead;

[numthreads(SLOTS / 4, 1, 1)]
void fill(uint3 group : SV_GroupID, uint lane : SV_GroupIndex) {
    uint owner = owners.Load(4 * group.x);
    uint g = owner & 0xffff;
    uint call = group.x - g;
    uint4 f = found.Load4(16 * group.x);
    Look l = from(f);
    uint many = drawn(l);
    bool packs = (f.w >> 23 & 1) != 0;

    // The triangles of the call's groups before this one.
    if (lane == 0) {
        ahead = 0;
    }
    GroupMemoryBarrierWithGroupSync();
    uint mine = 0;
    if (packs) {
        [loop] for (uint k = lane; k < g; k += SLOTS / 4) {
            mine += drawn(from(uint4(0, 0, 0, found.Load(16 * (call + k) + 12))));
        }
    }
    uint was;
    InterlockedAdd(ahead, mine, was);
    GroupMemoryBarrierWithGroupSync();
    uint before = packs ? ahead : g * SLOTS;
    if (lane == 0 && packs && (f.w >> 22 & 1) != 0) {
        records.Store((owner >> 16) * 20, 3 * (before + many));
    }

    uint none = g << 7;
    uint slots = packs ? many : SLOTS;
    uint base = state.Load(28);
    [unroll] for (uint s = 0; s < 4; s++) {
        uint t = lane * 4 + s;
        if (t < slots) {
            uint3 made = none.xxx;
            if (t < many) {
                made = triangle_of(l, t, none);
            }
            corners.Store3(((base + call) * SLOTS + before + t) * 12, made);
        }
    }
}
#else
[numthreads(SLOTS / 4, 1, 1)]
void fill(uint3 group : SV_GroupID, uint lane : SV_GroupIndex) {
    uint owner = owners.Load(4 * group.x);
    uint g = owner & 0xffff;
    Look l = look(owner >> 16, g);
    uint many = drawn(l);
    uint none = g << 7;
    uint3 out_corners[4];
    [unroll] for (uint k = 0; k < 4; k++) {
        uint t = lane * 4 + k;
        out_corners[k] = none.xxx;
        if (t < many) {
            out_corners[k] = triangle_of(l, t, none);
        }
    }
    uint to = ((state.Load(28) + group.x) * SLOTS + lane * 4) * 12;
    corners.Store4(to, uint4(out_corners[0], out_corners[1].x));
    corners.Store4(to + 16, uint4(out_corners[1].yz, out_corners[2].xy));
    corners.Store4(to + 32, uint4(out_corners[2].z, out_corners[3]));
}
#endif
