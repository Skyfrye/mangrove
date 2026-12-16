//! Vehicle categories, for the gauge's kind. Ported from the Evail pack for vodka
//! (evaildev/vodka-evail, GPL-3.0-or-later). The game's own vehicle list has
//! names but no classes; CptnTrainer's roster (https://github.com/CptnMathh/CptnTrainer,
//! GPL-3.0-or-later: `vehicles.rs` and the class rules in `tree.rs`) gives each model a kind and,
//! for cars, two-wheelers and emergency vehicles, a class by name. A model's hash in this game is
//! the low 64 bits of MurmurHash3_x64_128 (seed 0) of its lower-case name, so the roster's names
//! find the game's models.

/// `kind|model|name`, one vehicle a line.
const ROSTER: &str = include_str!("vehicles.txt");

/// The categories, in menu order; the last holds the game's vehicles the roster doesn't have.
const CATEGORIES: [&str; 16] = [
    "Super cars",
    "Race cars",
    "Muscle cars",
    "SUVs",
    "Off-road",
    "City cars",
    "Other cars",
    "Motorcycles",
    "Bicycles",
    "Trucks, vans & utility",
    "Emergency",
    "Military",
    "Boats",
    "Aircraft",
    "Other",
    "Not sorted",
];
const NOT_SORTED: usize = CATEGORIES.len() - 1;

/// Every model the roster knows, sorted by hash: its category (an index into [`CATEGORIES`]) and
/// its name.
fn table() -> &'static [(u64, usize, &'static str)] {
    static TABLE: std::sync::OnceLock<Vec<(u64, usize, &'static str)>> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| {
        let mut out: Vec<_> = ROSTER
            .lines()
            .filter_map(|l| {
                let mut f = l.trim().splitn(3, '|');
                let (kind, model, name) = (f.next()?, f.next()?, f.next()?);
                Some((model_key(model), category(kind, model, name), name))
            })
            .collect();
        out.sort_unstable_by_key(|e| e.0);
        out
    })
}

fn entry(model: u64) -> Option<&'static (u64, usize, &'static str)> {
    let t = table();
    t.binary_search_by_key(&model, |e| e.0).ok().map(|i| &t[i])
}

/// The category of the model with hash `model`.
pub fn category_of(model: u64) -> &'static str {
    CATEGORIES[entry(model).map_or(NOT_SORTED, |e| e.1)]
}

/// The name of the model with hash `model`, where the roster has it.
pub fn name_of(model: u64) -> Option<&'static str> {
    entry(model).map(|e| e.2)
}

fn index(name: &str) -> usize {
    CATEGORIES.iter().position(|c| *c == name).unwrap_or(NOT_SORTED)
}

fn category(kind: &str, model: &str, name: &str) -> usize {
    let m = model.to_lowercase();
    let n = name.to_lowercase();
    match kind {
        "Cars" => index(car_class(&n)),
        "Motorcycles & bicycles" => {
            const BICYCLE: [&str; 13] = [
                "bike", "bmx", "tribike", "velo", "bicycle", "fatbike", "mtb", "fixer", "fixter", "aerobike", "lombike",
                "pulsebike", "shiftefane",
            ];
            let bicycle = BICYCLE.iter().any(|k| m.contains(k) || n.contains(k))
                || matches!(m.as_str(), "blazer" | "scorcher" | "cruiser" | "tuff");
            index(if bicycle { "Bicycles" } else { "Motorcycles" })
        }
        "Emergency & military" => {
            const ARMY: [&str; 20] = [
                "valkyrie", "apc", "brigade", "cargobob", "lazer", "rhino", "ridgway", "buzzard", "hunter", "savanna",
                "annihilator", "akula", "crusader", "savage", "khanjali", "thruster", "volatol", "halftrack", "barrage",
                "oppressor",
            ];
            index(if ARMY.iter().any(|k| m.contains(k)) { "Military" } else { "Emergency" })
        }
        "Boats" => index("Boats"),
        "Aircraft" => index("Aircraft"),
        "Trucks, vans & utility" => index("Trucks, vans & utility"),
        _ => index("Other"),
    }
}

/// A car's class by name (`n` lower case): the first keyword found wins.
fn car_class(n: &str) -> &'static str {
    const HAS: &[(&str, &str)] = &[
        // Off-road first: these names also say "truck" or "suv".
        ("bfin", "Off-road"), ("kamacho", "Off-road"), ("riata", "Off-road"), ("sandking", "Off-road"),
        ("technical", "Off-road"), ("insurgent", "Off-road"), ("caracara", "Off-road"), ("blazer", "Off-road"),
        ("outlaw", "Off-road"), ("rebel", "Off-road"), ("squaddie", "Off-road"), ("bodhi", "Off-road"),
        ("dune", "Off-road"), ("boor", "Off-road"), ("menacer", "Off-road"),
        // SUVs and crossovers.
        ("cavalcade", "SUVs"), ("granger", "SUVs"), ("habenero", "SUVs"), ("huntley", "SUVs"), ("patriot", "SUVs"),
        ("radi", "SUVs"), ("seminole", "SUVs"), ("toros", "SUVs"), ("xls", "SUVs"), ("cognoscenti", "SUVs"),
        ("dubsta", "SUVs"), ("fq2", "SUVs"), ("landstalker", "SUVs"), ("paleto", "SUVs"), ("rocoto", "SUVs"),
        ("rumpo", "SUVs"), ("sadler", "SUVs"), ("schafter", "SUVs"), ("solar", "SUVs"), ("warrener", "SUVs"),
        ("baller", "SUVs"), ("contender", "SUVs"), ("dorado", "SUVs"), ("yosemite", "SUVs"), ("everon", "SUVs"),
        ("roundwood", "SUVs"), ("zion", "SUVs"), ("astron", "SUVs"), ("draugur", "SUVs"), ("jefferies", "SUVs"),
        ("tahoma", "SUVs"), ("futo", "SUVs"), ("mesa", "SUVs"),
        // The fastest names before "Race cars".
        ("osiris", "Super cars"), ("zentorno", "Super cars"), ("t20", "Super cars"), ("prototipo", "Super cars"),
        ("italirsx", "Super cars"), ("italigtb", "Super cars"), ("nero", "Super cars"), ("pariah", "Super cars"),
        ("reaper", "Super cars"), ("tyrus", "Super cars"), ("entity xf", "Super cars"), ("vacca", "Super cars"),
        ("infernus", "Super cars"), ("turismo", "Super cars"), ("sultan rs", "Super cars"), ("jester rr", "Super cars"),
        ("comet sr", "Super cars"), ("elegy rh8", "Super cars"), ("pfister", "Super cars"), ("emerus", "Super cars"),
        ("lazer", "Super cars"), ("thrax", "Super cars"), ("tigon", "Super cars"), ("visione", "Super cars"),
        ("ninef", "Super cars"), ("811", "Super cars"),
        // Muscle.
        ("hermes", "Muscle cars"), ("manana", "Muscle cars"), ("primo", "Muscle cars"), ("gauntlet", "Muscle cars"),
        ("blade", "Muscle cars"), ("stanier", "Muscle cars"), ("slamvan", "Muscle cars"), ("hellion", "Muscle cars"),
        ("tampa", "Muscle cars"), ("buccaneer", "Muscle cars"), ("tulip", "Muscle cars"), ("chavos", "Muscle cars"),
        ("vamos", "Muscle cars"), ("walton", "Muscle cars"), ("chino", "Muscle cars"), ("impaler", "Muscle cars"),
        ("rhapsody", "Muscle cars"), ("surfer", "Muscle cars"), ("hotring", "Muscle cars"), ("pigalle", "Muscle cars"),
        ("euros", "Muscle cars"), ("sabre", "Muscle cars"), ("ruiner", "Muscle cars"), ("vigero", "Muscle cars"),
        ("virgo", "Muscle cars"), ("washington", "Muscle cars"), ("yankton", "Muscle cars"), ("sabregt", "Muscle cars"),
        ("phoenix", "Muscle cars"), ("nightshade", "Muscle cars"), ("clique", "Muscle cars"), ("deviant", "Muscle cars"),
        ("stafford", "Muscle cars"),
        // Sports cars and GTs.
        ("banshee", "Race cars"), ("elegy", "Race cars"), ("comet", "Race cars"), ("jester", "Race cars"),
        ("massacro", "Race cars"), ("specter", "Race cars"), ("sultan", "Race cars"), ("vectre", "Race cars"),
        ("zr350", "Race cars"), ("dominator", "Race cars"), ("jugular", "Race cars"), ("tempesta", "Race cars"),
        ("coquette", "Race cars"), ("feltzer", "Race cars"), ("furoregt", "Race cars"), ("mamba", "Race cars"),
        ("neo", "Race cars"), ("omnis", "Race cars"), ("rapid gt", "Race cars"), ("seven", "Race cars"),
        ("superd", "Race cars"), ("tailgater", "Race cars"), ("torero", "Race cars"), ("brawler", "Race cars"),
        ("felon", "Race cars"), ("kuruma", "Race cars"), ("entity", "Race cars"), ("calico", "Race cars"),
    ];
    // City compacts: the small runabouts by name.
    const CITY: &[&str] = &[
        "premier", "faction", "ingot", "issi", "panto", "pony", "weevil", "brioso", "blista", "prairie", "surge", "cog55",
        "kanjo", "youga", "bison", "dilettante", "emperor", "fugitive", "glendale",
    ];
    if let Some((_, class)) = HAS.iter().find(|(k, _)| n.contains(k)) {
        return class;
    }
    if CITY.iter().any(|k| n.contains(k)) {
        return "City cars";
    }
    "Other cars"
}

/// The game's model hash for a model name: MurmurHash3_x64_128 (seed 0) of the lower-case name,
/// low 64 bits (h1).
pub fn model_key(name: &str) -> u64 {
    let lower: Vec<u8> = name.bytes().map(|b| b.to_ascii_lowercase()).collect();
    murmur3_h1(&lower)
}

fn murmur3_h1(data: &[u8]) -> u64 {
    const C1: u64 = 0x87C3_7B91_1142_53D5;
    const C2: u64 = 0x4CF5_AD43_2745_937F;
    let fmix = |mut k: u64| {
        k ^= k >> 33;
        k = k.wrapping_mul(0xFF51_AFD7_ED55_8CCD);
        k ^= k >> 33;
        k = k.wrapping_mul(0xC4CE_B9FE_1A85_EC53);
        k ^ (k >> 33)
    };
    let (mut h1, mut h2) = (0u64, 0u64);
    let blocks = data.len() / 16;
    let word = |b: &[u8]| {
        let mut w = 0u64;
        for (i, &x) in b.iter().enumerate() {
            w |= (x as u64) << (8 * i);
        }
        w
    };
    for i in 0..blocks {
        let k1 = word(&data[16 * i..16 * i + 8]).wrapping_mul(C1).rotate_left(31).wrapping_mul(C2);
        h1 ^= k1;
        h1 = h1.rotate_left(27).wrapping_add(h2).wrapping_mul(5).wrapping_add(0x52DC_E729);
        let k2 = word(&data[16 * i + 8..16 * i + 16]).wrapping_mul(C2).rotate_left(33).wrapping_mul(C1);
        h2 ^= k2;
        h2 = h2.rotate_left(31).wrapping_add(h1).wrapping_mul(5).wrapping_add(0x3849_5AB5);
    }
    let tail = &data[16 * blocks..];
    if tail.len() > 8 {
        h2 ^= word(&tail[8..]).wrapping_mul(C2).rotate_left(33).wrapping_mul(C1);
    }
    if !tail.is_empty() {
        h1 ^= word(&tail[..tail.len().min(8)]).wrapping_mul(C1).rotate_left(31).wrapping_mul(C2);
    }
    h1 ^= data.len() as u64;
    h2 ^= data.len() as u64;
    h1 = h1.wrapping_add(h2);
    h2 = h2.wrapping_add(h1);
    h1 = fmix(h1);
    h2 = fmix(h2);
    h1.wrapping_add(h2)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_keys() {
        assert_eq!(model_key("sanchez"), 0x10D3_23D5_55AC_74DB);
        assert_eq!(model_key("buccaneer"), 0x5E9E_7A5F_19DC_7A1A);
        assert_eq!(model_key("policecruiser"), 0xFF3A_718B_E031_3962);
    }
}
