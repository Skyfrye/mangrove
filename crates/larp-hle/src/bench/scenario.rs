//! A bench scenario: fixed conditions, stops and camera flights, read from text.
//!
//! One directive per line, `#` starts a comment:
//!
//! ```text
//! clock 12 0            # the clock set to 12:00 and paused (`clock 12 0 run`: it goes on)
//! weather sunny         # a weather type by name (its joaat hash): the schedule moved to a day that has it
//! weather rain forced   # the type itself forced, whatever the schedule has (rain needs this)
//! wind 0                # wind speed
//! fov 50                # the bench camera's field of view (degrees)
//! start 8               # seconds the world must be up (drawn, no loading screen, faded in) first
//! settle 6              # seconds at a stop before its hold (streaming; logged)
//! hold 10               # seconds of a stop's hold (frame times kept)
//! clear 150             # CLEAR_AREA radius at each stop (0: none)
//! stop water 10 20 5 -5 90        # name, camera x y z, pitch, yaw (degrees, GTA axes)
//!
//! Angle units in practice: the numbers are degrees only where the layer converts them, that is
//! when it reads the title as taking radians (the default finding). Under `LARP_BENCH_ANGLES=degrees`,
//! which the owner-PC harness sets (bench1c.sh), they go to the title as written, and the title takes
//! radians: the scenario files used there (drive, street, house-floor) are written in radians. A
//! VIrage path csv's angles are degrees: convert them for such a scenario. Degrees given there turn
//! the view around (12-18, side session larp-shadowhalf).
//! stop deck rel 0 -6 3 -10 0      # `rel`: x y z from where the player stood at the start
//! flight sweep 450 100 250 400    # name, frames, then the frames a 3-frame capture starts at
//! point 0 0 10 -5 0               # the flight's path: two or more points (`rel` allowed),
//! point rel 50 0 10 -5 90         # walked at an even speed, one step per game frame
//! traffic 1                       # peds and traffic left as the title makes them (0: none, the default)
//! drive near view 1               # name, then a camera command (`settings::vehcam::parse`): the
//!                                 # player is put at the wheel of the nearest vehicle, which drives
//!                                 # by itself; the gameplay camera, settle, hold and a capture.
//!                                 # A scenario with drive steps has no stops or flights.
//! drive bike other view 0         # a word before the command says where the player is for the step:
//!                                 # car, boat, heli, plane, other (none of the four: bikes) puts the
//!                                 # player in the nearest such vehicle; foot takes the player out
//! kind motorbike 0x1234 0x5678    # a kind of the scenario's own: vehicles of these 64-bit models
//!                                 # (GET_ENTITY_MODEL's value), usable as a place after this line
//! clear_flags 0x38                # CLEAR_AREA's flags for the steps after it (0, the default,
//!                                 # clears nothing in this title; 0x38: ambient vehicles and peds)
//! clear_every 1                   # the clear repeated every second while a step settles
//! clear_hold 1                    # ... and through its hold or flight too
//! time_scale 0                    # the title's time scale for the steps after it (1 is never set)
//! steady 16                       # the steady clock (`steady`): a fixed 16 ms step every frame
//!                                 # (needs LARP_BENCH_STEADY=1) and the game's times held at one
//!                                 # instant from the bench's begin on; 0 (the default): off
//! flight cap 300 all              # `all`: every frame of the flight saved (and a few around it)
//! ```

/// A camera placement: position and (pitch, yaw) in degrees.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    pub pos: [f32; 3],
    /// Relative to the player's position at the start.
    pub rel: bool,
    pub pitch: f32,
    pub yaw: f32,
}

impl View {
    /// The view with `origin` applied if it is relative.
    pub fn at(&self, origin: [f32; 3]) -> View {
        if !self.rel {
            return *self;
        }
        View {
            pos: [self.pos[0] + origin[0], self.pos[1] + origin[1], self.pos[2] + origin[2]],
            rel: false,
            ..*self
        }
    }
}

/// Where a drive step can put the player.
pub const PLACES: [&str; 6] = ["car", "boat", "heli", "plane", "other", "foot"];

#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    Stop { name: String, view: View },
    /// `all`: every frame of the flight is saved (a burst from its first frame on).
    Flight { name: String, frames: u32, captures: Vec<u32>, all: bool, points: Vec<View> },
    /// The player driven around in a vehicle, with a camera command at its start.
    Drive { name: String, place: Option<String>, cam: String },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Scenario {
    pub name: String,
    pub clock: (i32, i32),
    /// `clock <h> <m> run`: the clock goes on (what builds up with game time, such as wet ground).
    pub clock_runs: bool,
    pub weather: String,
    pub weather_forced: bool,
    pub wind: f32,
    pub fov: f32,
    pub start: f32,
    pub settle: f32,
    pub hold: f32,
    pub clear: f32,
    /// Peds and traffic left to the title.
    pub traffic: bool,
    /// Kinds of the scenario's own: name and the 64-bit models of it.
    pub kinds: Vec<(String, Vec<u64>)>,
    pub steps: Vec<Step>,
    /// Per step: the limit-study probe set when it begins (`probe <text>` lines, each for the
    /// steps after it; `probe` alone: none; `larp_gpu::perfprobe`). `None`: left as it is.
    pub probes: Vec<Option<String>>,
    /// Per step: the filter of the vertex forms set when it begins (`meshvs <words>` lines,
    /// each for the steps after it; `meshvs` alone: the run's own; `larp_gpu::meshvs::set`).
    /// `None`: left as it is.
    pub meshvs: Vec<Option<String>>,
    /// Per step: the upscaler's render part asked for when it begins, as F10's mode setting does
    /// (`upscaler_scale <part>` lines, each for the steps after it; 0 the console's size;
    /// `larp_gpu::dlss::ask_scale`). The title makes its frame's targets again at each change.
    /// `None`: left as it is.
    pub upscaler_scale: Vec<Option<f32>>,
    /// Per step: CLEAR_AREA's flags (`clear_flags <n>` lines, each for the steps after it; 0, the
    /// default, clears nothing in this title).
    pub clear_flags: Vec<u64>,
    /// Seconds between repeats of the clear while a step settles (`clear_every <s>`; 0, the
    /// default: once, at the step's begin). Vehicles made while the map around a new place loads
    /// come after the first clear.
    pub clear_every: f32,
    /// `clear_hold 1`: `clear_every` goes on through a stop's hold and a flight too.
    pub clear_hold: bool,
    /// Per step: the title's time scale (`time_scale <x>` lines, each for the steps after it; 1,
    /// the default, is never set: older scenarios make no call).
    pub time_scale: Vec<f32>,
    /// `steady <ms>`: the steady clock's fixed step in milliseconds (`steady`); 0: off.
    pub steady: f32,
}

impl Scenario {
    pub fn parse(name: &str, text: &str) -> Result<Scenario, String> {
        let mut s = Scenario {
            name: name.to_owned(),
            clock: (12, 0),
            clock_runs: false,
            weather: "sunny".into(),
            weather_forced: false,
            wind: 0.0,
            fov: 50.0,
            start: 8.0,
            settle: 6.0,
            hold: 10.0,
            clear: 0.0,
            traffic: false,
            kinds: Vec::new(),
            steps: Vec::new(),
            probes: Vec::new(),
            meshvs: Vec::new(),
            upscaler_scale: Vec::new(),
            clear_flags: Vec::new(),
            clear_every: 0.0,
            clear_hold: false,
            time_scale: Vec::new(),
            steady: 0.0,
        };
        let mut probe: Option<String> = None;
        let mut meshvs: Option<String> = None;
        let mut upscaler_scale: Option<f32> = None;
        let mut clear_flags = 0u64;
        let mut time_scale = 1.0f32;
        for (n, raw) in text.lines().enumerate() {
            let line = raw.split('#').next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }
            let bad = |why: &str| format!("line {}: {why}: `{line}`", n + 1);
            let words: Vec<&str> = line.split_whitespace().collect();
            let num = |i: usize| -> Result<f32, String> {
                words.get(i).ok_or_else(|| bad("a number is missing"))?.parse::<f32>().map_err(|_| bad("not a number"))
            };
            let view = |from: usize| -> Result<View, String> {
                let (rel, at) = if words.get(from) == Some(&"rel") { (true, from + 1) } else { (false, from) };
                if words.len() != at + 5 {
                    return Err(bad("a view is x y z pitch yaw"));
                }
                Ok(View { pos: [num(at)?, num(at + 1)?, num(at + 2)?], rel, pitch: num(at + 3)?, yaw: num(at + 4)? })
            };
            match words[0] {
                "clock" => {
                    s.clock = (num(1)? as i32, words.get(2).map_or(Ok(0.0), |_| num(2))? as i32);
                    s.clock_runs = match words.get(3).copied() {
                        None => false,
                        Some("run") => true,
                        Some(_) => return Err(bad("a clock's third word is `run`")),
                    };
                }
                "weather" => {
                    s.weather = words.get(1).ok_or_else(|| bad("which weather"))?.to_string();
                    s.weather_forced = match words.get(2).copied() {
                        None => false,
                        Some("forced") => true,
                        Some(_) => return Err(bad("a weather's second word is `forced`")),
                    };
                }
                "wind" => s.wind = num(1)?,
                "fov" => s.fov = num(1)?,
                "start" => s.start = num(1)?,
                "settle" => s.settle = num(1)?,
                "hold" => s.hold = num(1)?,
                "clear" => s.clear = num(1)?,
                "traffic" => s.traffic = num(1)? != 0.0,
                "clear_flags" => {
                    let w = words.get(1).ok_or_else(|| bad("which flags"))?;
                    clear_flags = match w.strip_prefix("0x") {
                        Some(hex) => u64::from_str_radix(hex, 16),
                        None => w.parse::<u64>(),
                    }
                    .map_err(|_| bad("flags are a number (0x for hex)"))?;
                }
                "clear_every" => s.clear_every = num(1)?,
                "clear_hold" => s.clear_hold = num(1)? != 0.0,
                "time_scale" => time_scale = num(1)?,
                "steady" => s.steady = num(1)?.max(0.0),
                "kind" => {
                    let name = words.get(1).ok_or_else(|| bad("a kind needs a name"))?.to_string();
                    let models = words[2..]
                        .iter()
                        .map(|w| u64::from_str_radix(w.trim_start_matches("0x"), 16).map_err(|_| bad("a model is a hex number")))
                        .collect::<Result<Vec<_>, _>>()?;
                    s.kinds.push((name, models));
                }
                "drive" => {
                    let name = words.get(1).ok_or_else(|| bad("a drive needs a name"))?.to_string();
                    let place = words.get(2).filter(|w| PLACES.contains(w) || s.kinds.iter().any(|k| k.0 == **w)).map(|w| w.to_string());
                    let cam = words[2 + usize::from(place.is_some()).min(words.len().saturating_sub(2))..].join(" ");
                    crate::settings::vehcam::parse(&cam).map_err(|e| bad(&e))?;
                    s.steps.push(Step::Drive { name, place, cam });
                    s.probes.push(probe.clone());
                    s.meshvs.push(meshvs.clone());
                    s.upscaler_scale.push(upscaler_scale);
                    s.clear_flags.push(clear_flags);
                    s.time_scale.push(time_scale);
                }
                "probe" => probe = Some(words.get(1).copied().unwrap_or("").to_owned()),
                "upscaler_scale" => upscaler_scale = Some(num(1)?.clamp(0.0, 1.0)),
                "meshvs" => meshvs = Some(words.get(1).copied().unwrap_or("").to_owned()),
                "stop" => {
                    let name = words.get(1).ok_or_else(|| bad("a stop needs a name"))?.to_string();
                    s.steps.push(Step::Stop { name, view: view(2)? });
                    s.probes.push(probe.clone());
                    s.meshvs.push(meshvs.clone());
                    s.upscaler_scale.push(upscaler_scale);
                    s.clear_flags.push(clear_flags);
                    s.time_scale.push(time_scale);
                }
                "flight" => {
                    let name = words.get(1).ok_or_else(|| bad("a flight needs a name"))?.to_string();
                    let frames = num(2)? as u32;
                    let all = words[3..].contains(&"all");
                    let captures =
                        (3..words.len()).filter(|&i| words[i] != "all").map(|i| num(i).map(|f| f as u32)).collect::<Result<Vec<_>, _>>()?;
                    s.steps.push(Step::Flight { name, frames: frames.max(2), captures, all, points: Vec::new() });
                    s.probes.push(probe.clone());
                    s.meshvs.push(meshvs.clone());
                    s.upscaler_scale.push(upscaler_scale);
                    s.clear_flags.push(clear_flags);
                    s.time_scale.push(time_scale);
                }
                "point" => match s.steps.last_mut() {
                    Some(Step::Flight { points, .. }) => points.push(view(1)?),
                    _ => return Err(bad("a point belongs to a flight")),
                },
                _ => return Err(bad("unknown directive")),
            }
        }
        for step in &s.steps {
            if let Step::Flight { name, points, .. } = step
                && points.len() < 2
            {
                return Err(format!("flight {name} has fewer than two points"));
            }
        }
        if s.drives() && s.steps.iter().any(|x| !matches!(x, Step::Drive { .. })) {
            return Err("a scenario with drive steps has no stops or flights".into());
        }
        if s.steps.is_empty() {
            return Err("no stops".into());
        }
        Ok(s)
    }

    /// Whether the scenario is a drive (the player in a vehicle, the gameplay camera).
    pub fn drives(&self) -> bool {
        self.steps.iter().any(|x| matches!(x, Step::Drive { .. }))
    }

    /// `LARP_BENCH`'s value: a built-in scenario's name, or a scenario file.
    pub fn named(value: &str) -> Result<Scenario, String> {
        let v = value.trim();
        match v {
            "survey" => Scenario::parse("survey", include_str!("survey.txt")),
            "docks" | "1" => Scenario::parse("docks", include_str!("docks.txt")),
            "steady-night" => Scenario::parse("steady-night", include_str!("steady-night.txt")),
            path => {
                let text = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e} (built in: docks, survey, steady-night)"))?;
                let name = std::path::Path::new(path).file_stem().map_or("file".into(), |s| s.to_string_lossy().into_owned());
                Scenario::parse(&name, &text)
            }
        }
    }
}

/// The point `t` (0..=1) of the way along `points`, by length (pitch and yaw blended too, yaw the
/// short way round).
pub fn along(points: &[View], t: f32) -> View {
    let seg = |a: &View, b: &View| {
        let d = [b.pos[0] - a.pos[0], b.pos[1] - a.pos[1], b.pos[2] - a.pos[2]];
        (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt()
    };
    let total: f32 = points.windows(2).map(|w| seg(&w[0], &w[1])).sum();
    let mut left = t.clamp(0.0, 1.0) * total;
    let last = points.len().saturating_sub(2);
    for (i, w) in points.windows(2).enumerate() {
        let l = seg(&w[0], &w[1]);
        if left <= l || i == last {
            let f = if l > 0.0 { (left / l).clamp(0.0, 1.0) } else { 1.0 };
            let lerp = |a: f32, b: f32| a + (b - a) * f;
            let mut dyaw = (w[1].yaw - w[0].yaw) % 360.0;
            if dyaw > 180.0 {
                dyaw -= 360.0;
            } else if dyaw < -180.0 {
                dyaw += 360.0;
            }
            return View {
                pos: [lerp(w[0].pos[0], w[1].pos[0]), lerp(w[0].pos[1], w[1].pos[1]), lerp(w[0].pos[2], w[1].pos[2])],
                rel: false,
                pitch: lerp(w[0].pitch, w[1].pitch),
                yaw: w[0].yaw + dyaw * f,
            };
        }
        left -= l;
    }
    points[points.len() - 1]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_stops_flights_and_settings() {
        let s = Scenario::parse(
            "t",
            "clock 18 30\nweather clear # comment\nsettle 3\nstop a 1 2 3 -5 90\nflight f 100 10 50\npoint rel 0 0 0 0 0\npoint 10 0 0 0 90\n",
        )
        .unwrap();
        assert_eq!((s.clock, s.clock_runs), ((18, 30), false));
        let runs = Scenario::parse("t", "clock 14 0 run\nstop a 1 2 3 -5 90\n").unwrap();
        assert_eq!((runs.clock, runs.clock_runs), ((14, 0), true));
        assert!(Scenario::parse("t", "clock 14 0 go\nstop a 1 2 3 -5 90\n").is_err());
        assert_eq!(s.weather, "clear");
        assert!(!s.weather_forced);
        let forced = Scenario::parse("t", "weather rain forced\nstop a 1 2 3 -5 90\n").unwrap();
        assert!(forced.weather == "rain" && forced.weather_forced);
        assert!(Scenario::parse("t", "weather rain often\nstop a 1 2 3 -5 90\n").is_err());
        assert_eq!(s.settle, 3.0);
        assert_eq!(s.steps.len(), 2);
        match &s.steps[1] {
            Step::Flight { frames, captures, points, all, .. } => {
                assert_eq!(*frames, 100);
                assert_eq!(captures, &vec![10, 50]);
                assert!(!all);
                assert!(points[0].rel && !points[1].rel);
            }
            _ => panic!(),
        }
        assert!(Scenario::parse("t", "point 1 2 3 4 5\n").is_err());
        assert!(Scenario::parse("t", "flight f 10\npoint 0 0 0 0 0\n").is_err());
    }

    #[test]
    fn an_upscaler_scale_line_is_for_the_steps_after_it() {
        let text = "stop a 1 2 3 0 0\nupscaler_scale 0.5\nstop b 1 2 3 0 0\nstop c 1 2 3 0 0\nupscaler_scale 7\nstop d 1 2 3 0 0\n";
        assert_eq!(Scenario::parse("t", text).unwrap().upscaler_scale, [None, Some(0.5), Some(0.5), Some(1.0)]);
        assert!(Scenario::parse("t", "upscaler_scale\nstop a 1 2 3 0 0\n").is_err());
    }

    /// A `meshvs` line is for the steps after it, as a `probe` line; alone, the run's own filter.
    #[test]
    fn a_meshvs_line_is_for_the_steps_after_it() {
        let s = Scenario::parse(
            "t",
            "stop a 1 2 3 -5 90\nmeshvs off\nstop b 1 2 3 -5 90\nprobe drop=mesh\nstop c 1 2 3 -5 90\n\
             meshvs on;class=a;only=Deferred\nstop d 1 2 3 -5 90\nmeshvs\nstop e 1 2 3 -5 90\n",
        )
        .unwrap();
        let word = |w: &str| Some(w.to_owned());
        assert_eq!(s.meshvs, [None, word("off"), word("off"), word("on;class=a;only=Deferred"), word("")]);
        assert_eq!(s.probes, [None, None, word("drop=mesh"), word("drop=mesh"), word("drop=mesh")]);
    }

    #[test]
    fn drive_steps_parse_and_stand_alone() {
        let s = Scenario::parse("t", "traffic 1\ndrive a asis\ndrive b view 0\ndrive c key\n").unwrap();
        assert!(s.traffic && s.drives());
        assert_eq!(s.steps[1], Step::Drive { name: "b".into(), place: None, cam: "view 0".into() });
        let s2 = Scenario::parse("t", "drive a other key\ndrive b foot asis\n").unwrap();
        assert_eq!(s2.steps[0], Step::Drive { name: "a".into(), place: Some("other".into()), cam: "key".into() });
        assert_eq!(s2.steps[1], Step::Drive { name: "b".into(), place: Some("foot".into()), cam: "asis".into() });
        assert!(Scenario::parse("t", "drive a foot\n").is_err());
        let s3 = Scenario::parse("t", "kind motorbike 0x1f 0xA0\ndrive a motorbike key\n").unwrap();
        assert_eq!(s3.kinds, [("motorbike".to_string(), vec![0x1f, 0xA0])]);
        assert_eq!(s3.steps[0], Step::Drive { name: "a".into(), place: Some("motorbike".into()), cam: "key".into() });
        assert!(Scenario::parse("t", "drive a motorbike key\n").is_err());
        assert!(Scenario::parse("t", "drive a view 9\n").is_err());
        assert!(Scenario::parse("t", "drive a\n").is_err());
        assert!(Scenario::parse("t", "stop a 1 2 3 -5 90\ndrive b asis\n").is_err());
        let s = Scenario::parse("t", "stop a 1 2 3 -5 90\n").unwrap();
        assert!(!s.traffic && !s.drives());
    }

    /// The steady bench's keys: per-step clear flags and time scale, the repeat, the hold, the
    /// steady clock and a flight saved whole; older scenarios mean what they meant.
    #[test]
    fn steady_keys_parse_per_step() {
        let s = Scenario::parse(
            "t",
            "clear 1500\nstop a 1 2 3 0 0\nclear_flags 0x38\nclear_every 1\nclear_hold 1\nsteady 16\n\
             stop b 1 2 3 0 0\ntime_scale 0\nflight c 300 all\npoint 0 0 0 0 0\npoint 1 0 0 0 0\n\
             clear_flags 8\nflight d 10 5\npoint 0 0 0 0 0\npoint 1 0 0 0 0\n",
        )
        .unwrap();
        assert_eq!(s.clear_flags, [0, 0x38, 0x38, 8]);
        assert_eq!(s.time_scale, [1.0, 1.0, 0.0, 0.0]);
        assert_eq!((s.clear_every, s.clear_hold, s.steady), (1.0, true, 16.0));
        match (&s.steps[2], &s.steps[3]) {
            (Step::Flight { all: true, captures: c, .. }, Step::Flight { all: false, captures: d, .. }) => {
                assert!(c.is_empty());
                assert_eq!(d, &vec![5]);
            }
            other => panic!("{other:?}"),
        }
        let old = Scenario::parse("t", "stop a 1 2 3 0 0\n").unwrap();
        assert_eq!((old.clear_flags[0], old.time_scale[0], old.clear_every, old.clear_hold, old.steady), (0, 1.0, 0.0, false, 0.0));
        assert!(Scenario::parse("t", "clear_flags x\nstop a 1 2 3 0 0\n").is_err());
    }

    #[test]
    fn built_in_scenarios_parse() {
        Scenario::named("survey").unwrap();
        Scenario::named("docks").unwrap();
        let s = Scenario::named("steady-night").unwrap();
        assert_eq!(s.steady, 16.0);
        assert!(s.steps.iter().any(|x| matches!(x, Step::Flight { all: true, .. })));
    }

    #[test]
    fn along_walks_by_length() {
        let p = |x: f32, yaw: f32| View { pos: [x, 0.0, 0.0], rel: false, pitch: 0.0, yaw };
        let pts = [p(0.0, 350.0), p(10.0, 10.0), p(30.0, 10.0)];
        let v = along(&pts, 0.5);
        assert!((v.pos[0] - 15.0).abs() < 1e-4);
        let v = along(&pts, 1.0 / 6.0);
        assert!((v.pos[0] - 5.0).abs() < 1e-4);
        assert!((v.yaw - 360.0).abs() < 1e-3, "short way round: {}", v.yaw);
        assert_eq!(along(&pts, 1.0).pos[0], 30.0);
    }
}
