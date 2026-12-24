//! The vertex form of mesh programs (`LARP_MESHVS`, `emit::translate_vertex_form`) on the
//! title's own programs: a class A mesh program becomes a vertex shader that calls nothing
//! of the mesh stage, declares the mesh form's per-vertex outputs element for element, and
//! passes the validator; a program of another class has no vertex form and says why; and
//! asking for a vertex form changes no mesh translation.
//!
//! Reads the local corpus; passes with a note when it is not there. That the two forms
//! compute the same values is not shown here (the offline equality harness does that).

mod support;

use larp_shader::emit::{self, Classes, FirstLane, GROUP_SEMANTIC, LaneClass, VertexOptions};
use larp_shader::{Container, FourCC, HwStage};

/// Class A mesh programs, by hash: a depth-only one, a G-buffer one, a skinned one, a
/// shadow one and a mirror one with fifteen first-lane reads.
const PLAIN: &[(&str, &str)] = &[
    ("00818d4565e1645a", "MS_VS_Transform_PositionOnly"),
    ("00283a12a1b9d541", "MS_VS_TransformD"),
    ("008bb5abfb399f36", "MSNC_VS_TransformSkinD"),
    ("0051f4809723ef37", "MS_VS_CascadeShadows_drawTexture"),
    ("01749fa6e39aa706", "MS_VS_MirrorReflectionTransformSkinD"),
];

/// What a vertex form may not call (`dx.op` names as the module statistics list them).
const MESH_OPS: &[&str] = &[
    "c.setMeshOutputCounts",
    "c.emitIndices",
    "c.storeVertexOutput",
    "c.storePrimitiveOutput",
    "c.flattenedThreadIdInGroup",
    "c.threadIdInGroup",
    "c.groupId",
    "c.waveReadLaneFirst",
    "c.wave",
    "c.quad",
    "c.larp.mark",
];

/// A signature part's elements: name, semantic index, system value, component type,
/// register, mask. (The mask of the columns never written is left out: the vertex form's
/// NaN block writes every column of the position.)
fn signature(dxil: &[u8], part: FourCC) -> Vec<(String, u32, u32, u32, u32, u8)> {
    let c = Container::parse(dxil).expect("a host container");
    let d = c.part(part).expect("the signature part").data;
    let word = |at: usize| u32::from_le_bytes(d[at..at + 4].try_into().unwrap());
    let (count, first) = (word(0) as usize, word(4) as usize);
    (0..count)
        .map(|k| {
            let e = first + 32 * k;
            let name_at = word(e + 4) as usize;
            let end = name_at + d[name_at..].iter().position(|&b| b == 0).unwrap();
            let name = String::from_utf8_lossy(&d[name_at..end]).into_owned();
            (name, word(e + 8), word(e + 12), word(e + 16), word(e + 20), d[e + 24])
        })
        .collect()
}

/// The calls of the module this thread finished last, as `c.<name>` words.
fn calls() -> Vec<String> {
    let stats = emit::take_stats().expect("the statistics of the module finished last");
    stats.split(' ').filter(|w| w.starts_with("c.")).map(|w| w.split('=').next().unwrap().to_owned()).collect()
}

fn read(hash: &str) -> Option<Vec<u8>> {
    let dir = support::corpus_dir()?;
    std::fs::read(dir.join(format!("{hash}.cdxil"))).ok()
}

#[test]
fn plain_mesh_programs_become_vertex_shaders() {
    if support::corpus_dir().is_none() {
        eprintln!("no corpus: skipped");
        return;
    }
    support::host_nv();
    emit::set_stats(true);
    #[cfg(windows)]
    let mut validator = emit::validator::Validator::default_path()
        .map(|path| emit::validator::Validator::load(Some(&path)).expect("dxil.dll loads"));
    #[cfg(windows)]
    if validator.is_none() {
        eprintln!("no dxil.dll found: the validator did not run");
    }
    let mut seen = 0;
    for (hash, family) in PLAIN {
        let Some(bytes) = read(hash) else {
            eprintln!("{hash}: not in the corpus, skipped");
            continue;
        };
        seen += 1;
        let mesh = emit::translate(&bytes).unwrap_or_else(|e| panic!("{hash} {family}: {e}"));
        let mesh_calls = calls();
        assert_eq!(mesh.stage, HwStage::Ms, "{hash}");
        assert!(mesh_calls.iter().any(|c| c == "c.setMeshOutputCounts"), "{hash}: the mesh form is a mesh shader");
        let (class, counts) = emit::mesh_lane_class(&bytes).unwrap();
        assert_eq!(class, LaneClass::Plain, "{hash} {family}");

        #[cfg_attr(not(windows), allow(unused_mut))]
        let mut form = emit::translate_vertex_form(&bytes, VertexOptions::default()).unwrap_or_else(|e| panic!("{hash} {family}: {e}"));
        let vertex_calls = calls();
        assert_eq!(form.class, LaneClass::Plain);
        assert_eq!(form.vertices, 3 * counts.max_primitives.min(counts.threads), "{hash}");
        assert_eq!(form.vertices, 384, "{hash}: three vertices for each of 128 primitives");

        // A vertex shader: the program kind in the DXIL part's version word.
        let c = Container::parse(&form.shader.dxil).unwrap();
        let dxil = c.part(FourCC::DXIL).unwrap().data;
        assert_eq!(u32::from_le_bytes(dxil[0..4].try_into().unwrap()) >> 16, 1, "{hash}: program kind");
        assert!(c.part(FourCC::PSG1).is_none(), "{hash}: no per-primitive signature");

        // Nothing of the mesh stage, no wave operation, no marker.
        for op in MESH_OPS {
            assert!(!vertex_calls.iter().any(|c| c.starts_with(op)), "{hash} {family}: {op} in {vertex_calls:?}");
        }
        assert!(vertex_calls.iter().any(|c| c == "c.loadInput.i32"), "{hash}: reads its vertex id");
        assert!(vertex_calls.iter().any(|c| c == "c.storeOutput.f32"), "{hash}: stores its outputs");
        // Everything else it calls, the mesh form calls too: the same loads and arithmetic.
        for call in &vertex_calls {
            let own = call == "c.loadInput.i32" || call.starts_with("c.storeOutput.");
            assert!(own || mesh_calls.contains(call), "{hash} {family}: {call} is not in the mesh form");
        }

        // The inputs: the vertex id and the group, a word for each instance.
        let inputs = signature(&form.shader.dxil, FourCC::ISG1);
        let named: Vec<(&str, u32, u32, u32)> = inputs.iter().map(|e| (e.0.as_str(), e.2, e.3, e.4)).collect();
        // (system value 6 the vertex id, 0 none; component type 1 unsigned)
        assert_eq!(named, [("SV_VertexID", 6, 1, 0), (GROUP_SEMANTIC, 0, 1, 1)], "{hash}");

        // The outputs: the mesh form's, element for element.
        let (outputs, of_mesh) = (signature(&form.shader.dxil, FourCC::OSG1), signature(&mesh.dxil, FourCC::OSG1));
        assert_eq!(outputs, of_mesh, "{hash} {family}: output signature");
        assert!(outputs.iter().any(|e| e.2 == 1), "{hash}: a position");

        // The same user data, views and samplers as the mesh form binds.
        assert_eq!(form.shader.stage, HwStage::Ms);
        assert_eq!(form.shader.user_data, mesh.user_data, "{hash}");
        assert_eq!(form.shader.root_cbvs, mesh.root_cbvs, "{hash}");
        assert_eq!(form.shader.root_srvs, mesh.root_srvs, "{hash}");
        assert_eq!(form.shader.table_cbvs, mesh.table_cbvs, "{hash}");
        assert_eq!(form.shader.samplers, mesh.samplers, "{hash}");
        assert!(form.shader.root_uavs.is_empty(), "{hash}");

        #[cfg(windows)]
        if let Some(v) = validator.as_mut() {
            v.validate(&mut form.shader.dxil).unwrap_or_else(|e| panic!("{hash} {family}: {e}"));
        }

        // Asking for the vertex form changed no mesh translation, before or after.
        let again = emit::translate(&bytes).unwrap();
        assert_eq!(again.dxil, mesh.dxil, "{hash}: the mesh form after its vertex form was made");
        // And the vertex form is the same when made again.
        let twice = emit::translate_vertex_form(&bytes, VertexOptions::default()).unwrap();
        #[cfg(not(windows))]
        assert_eq!(twice.shader.dxil, form.shader.dxil, "{hash}");
        // (the validator signs the container it is given: compare the code)
        let code = |d: &[u8]| Container::parse(d).unwrap().part(FourCC::DXIL).unwrap().data.to_vec();
        assert_eq!(code(&twice.shader.dxil), code(&form.shader.dxil), "{hash}: the vertex form made twice");
    }
    assert!(seen > 0, "none of the programs is in the corpus");
}

/// A program whose first-lane reads take a lane's own value has a vertex form by the
/// options: with a companion pass where every lane of the wave runs the read (not with
/// class A alone), and under a branch the lanes take differently only when asked for
/// (`abc`). Programs of other stages have none. Each refusal says why.
#[test]
fn other_classes_follow_the_options() {
    emit::set_stats(true);
    let Some(dir) = support::corpus_dir() else {
        eprintln!("no corpus: skipped");
        return;
    };
    support::host_nv();
    let mut found = [false; 4];
    for (hash, path, size) in support::corpus_files(&dir) {
        if found.iter().all(|&f| f) {
            break;
        }
        if size > 60_000 {
            continue;
        }
        let Ok(bytes) = std::fs::read(&path) else { continue };
        let stage = support::stage_of(&bytes);
        if stage != Some(HwStage::Ms) {
            // one vertex and one pixel program: no mesh program, no vertex form
            let k = match stage {
                Some(HwStage::Vs) => 2,
                Some(HwStage::Ps) => 3,
                _ => continue,
            };
            if !found[k] && emit::translate(&bytes).is_ok() {
                found[k] = true;
                let e = emit::translate_vertex_form(&bytes, VertexOptions::default()).expect_err("no mesh program");
                assert!(e.to_string().contains("no mesh program"), "{hash}: {e}");
            }
            continue;
        }
        let Ok((class, counts)) = emit::mesh_lane_class(&bytes) else { continue };
        let (k, word) = match class {
            LaneClass::Companion => (0, "a lane's own value"),
            LaneClass::LaneGuarded => (1, "a branch the lanes take differently"),
            _ => continue,
        };
        if found[k] {
            continue;
        }
        found[k] = true;
        // (refused with these classes, made with those)
        let (without, with) = if class == LaneClass::Companion { (Classes::A, Classes::Ab) } else { (Classes::Ab, Classes::Abc) };
        let e = emit::translate_vertex_form(&bytes, VertexOptions { classes: without, ..VertexOptions::default() }).expect_err("no vertex form");
        assert!(e.to_string().contains(word), "{hash}: {e}");
        let form = emit::translate_vertex_form(&bytes, VertexOptions { classes: with, ..VertexOptions::default() }).unwrap_or_else(|e| panic!("{hash}: {e}"));
        let made = calls();
        assert_eq!(form.class, class);
        assert_eq!(form.vertices, 384, "{hash}");
        assert!(!made.iter().any(|c| c.starts_with("c.wave") || c == "c.emitIndices" || c == "c.setMeshOutputCounts"), "{hash}: {made:?}");
        let host = emit::translate_vertex_form(&bytes, VertexOptions { classes: with, first: FirstLane::Host, ..VertexOptions::default() }).unwrap();
        #[cfg(windows)]
        if let Some(v) = emit::validator::Validator::default_path().and_then(|p| emit::validator::Validator::load(Some(&p)).ok()).as_mut() {
            v.validate(&mut form.shader.dxil.clone()).unwrap_or_else(|e| panic!("{hash}: {e}"));
        }
        if class == LaneClass::Companion {
            // the companion runs as the first lane of the console's wave, or of the host's
            // 32 lanes: other code where the console's wave is 64
            assert_eq!(counts.wave, 64, "{hash}");
            assert_ne!(form.shader.dxil, host.shader.dxil, "{hash}");
        } else {
            assert_eq!(form.shader.dxil, host.shader.dxil, "{hash}: no companion, no wave");
        }
        // (the mesh form after it is the one before it)
        assert_eq!(emit::translate(&bytes).unwrap().dxil, emit::translate(&bytes).unwrap().dxil);
    }
    assert!(found[0] && found[1], "a companion and a lane-guarded program among the corpus's small ones: {found:?}");
}
