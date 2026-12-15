// Ported from Ignition's ExeIdentity.cs, (c) 2026 zro, MIT License
//! ExeIdentity.cs: what a program says it is. Ignition wrote the game's description and icon into
//! the resources of the exe it starts. Mangrove's programs carry a build stamp as text
//! (`<<MANGROVE-STAMP build=34 commit=e0b6e2d>>`, made when the build is made, `builds.rs`), so
//! the identity here is that stamp: [`of`] reads it without starting the program, [`has`] says
//! whether it is there. Nothing is ever written into a program: [`ensure`] only says so.

use std::path::Path;

use crate::builds::{self, Known};

/// Who a program is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    /// The build number, empty for an unnumbered or unknown one.
    pub build: String,
    pub commit: String,
    pub known: Known,
}

impl Identity {
    /// `build 34 (e0b6e2d)`, as the Builds page and the history write it.
    pub fn label(&self) -> String {
        match (self.build.is_empty(), self.commit.is_empty(), self.known) {
            (_, _, Known::Unknown) => "unknown build".to_owned(),
            (false, false, _) => format!("build {} ({})", self.build, self.commit),
            (false, true, _) => format!("build {}", self.build),
            (true, false, _) => format!("unnumbered build ({})", self.commit),
            (true, true, _) => "unnumbered build".to_owned(),
        }
    }
}

/// Whether the program carries a build stamp.
pub fn has(exe: &Path) -> bool {
    builds::read_stamp(exe).is_some()
}

/// The identity of the program at `exe`: its stamp, or (for the program that runs) its own, else
/// unknown. Never starts it.
pub fn of(exe: &Path, own_exe: &Path) -> Identity {
    if let Some((build, commit)) = builds::read_stamp(exe) {
        return Identity { build, commit, known: Known::Marker };
    }
    if builds::same_path(exe, own_exe) {
        let (build, commit) = crate::history::split_stamp(&crate::summary::build_stamp());
        return Identity { build, commit, known: Known::Running };
    }
    Identity { build: String::new(), commit: String::new(), known: Known::Unknown }
}

/// Ignition's `Ensure` gave a program the game's description and icon. Mangrove's programs are
/// stamped when they are built and are never changed here; the answer says why nothing was done.
pub fn ensure(exe: &Path) -> Result<(), String> {
    if has(exe) {
        Ok(())
    } else {
        Err(format!("{} carries no build stamp; the stamp is made with the build and nothing is written into a program here", exe.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui_logic::temp;

    #[test]
    fn a_stamp_in_the_bytes_is_read_and_an_unstamped_program_is_unknown() {
        let d = temp("identity");
        let exe = d.join("mangrove.exe");
        let head = ["<<MANGROVE", "-STAMP build="].concat();
        std::fs::write(&exe, format!("MZ....{head}34 commit=e0b6e2d>>....")).unwrap();
        let id = of(&exe, &d.join("other.exe"));
        assert_eq!((id.build.as_str(), id.commit.as_str(), id.known), ("34", "e0b6e2d", Known::Marker));
        assert_eq!(id.label(), "build 34 (e0b6e2d)");
        assert!(has(&exe) && ensure(&exe).is_ok());
        let plain = d.join("old.exe");
        std::fs::write(&plain, b"MZ nothing").unwrap();
        assert_eq!(of(&plain, &exe).known, Known::Unknown);
        assert!(ensure(&plain).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }
}
