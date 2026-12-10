//! A bench scenario: fixed conditions, stops and camera flights, read from text.
//!
//! One directive per line, `#` starts a comment:
//!
//! ```text
//! clock 12 0            # the clock set to 12:00 and paused
//! weather sunny         # a weather type by name (its joaat hash)
//! wind 0                # wind speed
//! fov 50                # the bench camera's field of view (degrees)
//! start 8               # seconds the world must be up (drawn, no loading screen, faded in) first
//! settle 6              # seconds at a stop before its hold (streaming; logged)
//! hold 10               # seconds of a stop's hold (frame times kept)
//! clear 150             # CLEAR_AREA radius at each stop (0: none)
//! stop water 10 20 5 -5 90        # name, camera x y z, pitch, yaw (degrees, GTA axes)
//! stop deck rel 0 -6 3 -10 0      # `rel`: x y z from where the player stood at the start
//! flight sweep 450 100 250 400    # name, frames, then the frames a 3-frame capture starts at
//! point 0 0 10 -5 0               # the flight's path: two or more points (`rel` allowed),
//! point rel 50 0 10 -5 90         # walked at an even speed, one step per game frame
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

#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    Stop { name: String, view: View },
    Flight { name: String, frames: u32, captures: Vec<u32>, points: Vec<View> },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Scenario {
    pub name: String,
    pub clock: (i32, i32),
    pub weather: String,
    pub wind: f32,
    pub fov: f32,
    pub start: f32,
    pub settle: f32,
    pub hold: f32,
    pub clear: f32,
    pub steps: Vec<Step>,
}

impl Scenario {
    pub fn parse(name: &str, text: &str) -> Result<Scenario, String> {
        let mut s = Scenario {
            name: name.to_owned(),
            clock: (12, 0),
            weather: "sunny".into(),
            wind: 0.0,
            fov: 50.0,
            start: 8.0,
            settle: 6.0,
            hold: 10.0,
            clear: 0.0,
            steps: Vec::new(),
        };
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
                "clock" => s.clock = (num(1)? as i32, words.get(2).map_or(Ok(0.0), |_| num(2))? as i32),
                "weather" => s.weather = words.get(1).ok_or_else(|| bad("which weather"))?.to_string(),
                "wind" => s.wind = num(1)?,
                "fov" => s.fov = num(1)?,
                "start" => s.start = num(1)?,
                "settle" => s.settle = num(1)?,
                "hold" => s.hold = num(1)?,
                "clear" => s.clear = num(1)?,
                "stop" => {
                    let name = words.get(1).ok_or_else(|| bad("a stop needs a name"))?.to_string();
                    s.steps.push(Step::Stop { name, view: view(2)? });
                }
                "flight" => {
                    let name = words.get(1).ok_or_else(|| bad("a flight needs a name"))?.to_string();
                    let frames = num(2)? as u32;
                    let captures = (3..words.len()).map(|i| num(i).map(|f| f as u32)).collect::<Result<Vec<_>, _>>()?;
                    s.steps.push(Step::Flight { name, frames: frames.max(2), captures, points: Vec::new() });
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
        if s.steps.is_empty() {
            return Err("no stops".into());
        }
        Ok(s)
    }

    /// `LARP_BENCH`'s value: a built-in scenario's name, or a scenario file.
    pub fn named(value: &str) -> Result<Scenario, String> {
        let v = value.trim();
        match v {
            "survey" => Scenario::parse("survey", include_str!("survey.txt")),
            "docks" | "1" => Scenario::parse("docks", include_str!("docks.txt")),
            path => {
                let text = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e} (built in: docks, survey)"))?;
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
        assert_eq!(s.clock, (18, 30));
        assert_eq!(s.weather, "clear");
        assert_eq!(s.settle, 3.0);
        assert_eq!(s.steps.len(), 2);
        match &s.steps[1] {
            Step::Flight { frames, captures, points, .. } => {
                assert_eq!(*frames, 100);
                assert_eq!(captures, &vec![10, 50]);
                assert!(points[0].rel && !points[1].rel);
            }
            _ => panic!(),
        }
        assert!(Scenario::parse("t", "point 1 2 3 4 5\n").is_err());
        assert!(Scenario::parse("t", "flight f 10\npoint 0 0 0 0 0\n").is_err());
    }

    #[test]
    fn built_in_scenarios_parse() {
        Scenario::named("survey").unwrap();
        Scenario::named("docks").unwrap();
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
