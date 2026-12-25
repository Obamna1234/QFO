//! User-granted paths: QFO "only touches what the user selected".
//!
//! Every path the app reads or writes must come from something the user did:
//! a file or folder dialog, a drag and drop onto the window, or a queue file
//! the user opened (which grants exactly the files it lists). The interface
//! never sends paths; it sends ids, and the backend checks every path it is
//! about to use against this set.
//!
//! Phone folders and files (phone paths, `qfo_core::phonepath`) are granted
//! the same way: only from what the user picked in QFO's own phone browser,
//! whose listings come from the phone through the backend.

use qfo_core::phonepath::{has_phone_scheme, PhonePath};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// The set of granted folders (with everything inside) and single files.
#[derive(Debug, Default, Clone)]
pub struct Grants {
    /// Granted folders, as given and canonical.
    dirs: Vec<PathBuf>,
    /// Granted single files, as given and canonical.
    files: HashSet<PathBuf>,
    /// Granted phone folders and files (with everything inside).
    phone: Vec<PhonePath>,
}

fn forms(path: &Path) -> Vec<PathBuf> {
    let mut v = vec![path.to_path_buf()];
    if let Ok(c) = std::fs::canonicalize(path) {
        if c != path {
            v.push(c);
        }
    }
    v
}

impl Grants {
    pub fn new() -> Self {
        Self::default()
    }

    /// Grants a folder chosen by the user (and everything inside it).
    /// Relative paths are never granted.
    pub fn grant_dir(&mut self, dir: &Path) {
        if has_phone_scheme(dir) {
            self.grant_phone(dir);
            return;
        }
        if !dir.is_absolute() {
            return;
        }
        for f in forms(dir) {
            if !self.dirs.contains(&f) {
                self.dirs.push(f);
            }
        }
    }

    /// Grants exactly one file.
    pub fn grant_file(&mut self, file: &Path) {
        if has_phone_scheme(file) {
            self.grant_phone(file);
            return;
        }
        if !file.is_absolute() {
            return;
        }
        self.files.extend(forms(file));
    }

    /// Grants a dropped or chosen path: a folder with its contents, or a file.
    pub fn grant(&mut self, path: &Path) {
        if has_phone_scheme(path) {
            self.grant_phone(path);
        } else if path.is_dir() {
            self.grant_dir(path);
        } else {
            self.grant_file(path);
        }
    }

    /// Grants a phone folder or file the user picked in QFO's phone
    /// browser (and everything inside it). Not a valid phone path: nothing.
    pub fn grant_phone(&mut self, path: &Path) {
        if let Some(p) = PhonePath::parse(path) {
            if !self.phone.iter().any(|g| p.starts_with(g)) {
                self.phone.retain(|g| !g.starts_with(&p));
                self.phone.push(p);
            }
        }
    }

    fn covers(&self, p: &Path) -> bool {
        self.files.contains(p) || self.dirs.iter().any(|d| p.starts_with(d))
    }

    /// Whether `path` is inside something the user chose. The path is
    /// checked as given (component-wise, so `..` cannot climb out) and,
    /// when it exists, with links resolved, so a link inside a granted
    /// folder cannot lead outside it.
    pub fn allows(&self, path: &Path) -> bool {
        if has_phone_scheme(path) {
            return PhonePath::parse(path)
                .is_some_and(|p| self.phone.iter().any(|g| p.starts_with(g)));
        }
        if !path.is_absolute()
            || path
                .components()
                .any(|c| c == std::path::Component::ParentDir)
        {
            return false;
        }
        if !self.covers(path) {
            return false;
        }
        match std::fs::canonicalize(path) {
            Ok(c) => self.covers(&c),
            // A path that does not exist (a drive that was unplugged) can
            // not be opened anyway; the lexical check above decides.
            Err(_) => true,
        }
    }

    /// Forgets every single-file grant (used when a new queue replaces the
    /// old one); granted folders stay.
    pub fn clear_files(&mut self) {
        self.files.clear();
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.dirs.is_empty() && self.files.is_empty() && self.phone.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_chosen_folders_and_files_are_allowed() {
        let t = tempfile::tempdir().unwrap();
        let music = t.path().join("Music");
        let other = t.path().join("Other");
        std::fs::create_dir_all(music.join("Album")).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(music.join("Album/a.mp3"), b"x").unwrap();
        std::fs::write(other.join("b.mp3"), b"x").unwrap();
        std::fs::write(other.join("c.mp3"), b"x").unwrap();

        let mut g = Grants::new();
        assert!(g.is_empty());
        assert!(!g.allows(&music.join("Album/a.mp3")), "nothing granted yet");
        g.grant(&music);
        g.grant(&other.join("b.mp3"));
        assert!(g.allows(&music.join("Album/a.mp3")));
        assert!(g.allows(&music));
        assert!(g.allows(&other.join("b.mp3")));
        assert!(
            !g.allows(&other.join("c.mp3")),
            "a sibling of a granted file"
        );
        assert!(!g.allows(&other), "the folder of a granted file");
        assert!(!g.allows(t.path()), "the parent of a granted folder");
        assert!(
            !g.allows(&music.join("../Other/c.mp3")),
            "climbing out with .."
        );
        assert!(!g.allows(Path::new("Music/Album/a.mp3")), "relative paths");
        // Component-wise: "Music2" is not inside "Music".
        assert!(!g.allows(&t.path().join("Music2/x.mp3")));
        g.clear_files();
        assert!(!g.allows(&other.join("b.mp3")));
    }

    #[test]
    fn only_chosen_phone_folders_are_allowed() {
        let key = qfo_core::phonepath::device_key("samsung", "SM-S921B", "X");
        let root = PathBuf::from(format!("qfo-phone:/{key}/00010001"));
        let music = root.join("Music");
        let mut g = Grants::new();
        assert!(!g.allows(&music.join("a.mp3")));
        g.grant(&music);
        assert!(g.allows(&music.join("a.mp3")));
        assert!(g.allows(&music.join("Album/b.mp3")));
        assert!(!g.allows(&root.join("DCIM/c.jpg")), "a sibling folder");
        assert!(!g.allows(&root), "the parent");
        assert!(!g.allows(&music.join("../DCIM/c.jpg")), "climbing out");
        assert!(!g.allows(Path::new("qfo-phone:/nothex/00010001/Music")));
        // Another phone with the same folder names.
        let other = qfo_core::phonepath::device_key("samsung", "SM-S921B", "Y");
        assert!(!g.allows(&PathBuf::from(format!(
            "qfo-phone:/{other}/00010001/Music/a.mp3"
        ))));
        // A single file from a queue file.
        g.grant_file(&root.join("Download/x.mp3"));
        assert!(g.allows(&root.join("Download/x.mp3")));
        assert!(!g.allows(&root.join("Download/y.mp3")));
    }

    #[cfg(unix)]
    #[test]
    fn a_link_inside_a_granted_folder_cannot_lead_outside() {
        let t = tempfile::tempdir().unwrap();
        let music = t.path().join("Music");
        let secret = t.path().join("secret");
        std::fs::create_dir_all(&music).unwrap();
        std::fs::create_dir_all(&secret).unwrap();
        std::fs::write(secret.join("s.mp3"), b"x").unwrap();
        std::os::unix::fs::symlink(&secret, music.join("link")).unwrap();
        let mut g = Grants::new();
        g.grant(&music);
        assert!(!g.allows(&music.join("link/s.mp3")));
    }
}
