//! Mounted volumes (plain drives): the home drive, internal disks, USB
//! sticks, SD cards and external drives.
//!
//! - Windows: `GetLogicalDriveStringsW`, `GetDriveTypeW`,
//!   `GetVolumeInformationW` and `GetDiskFreeSpaceExW`; network drives are
//!   left out (QFO never reaches other computers).
//! - macOS: the entries of `/Volumes` (local file systems only) plus the
//!   home folder's volume.
//! - Linux: `/proc/self/mountinfo`, filtered to mounts under `/media`,
//!   `/run/media` and `/mnt` and to removable block devices, plus the home
//!   folder's volume.

use serde::Serialize;
use std::borrow::Cow;
use std::path::{Path, PathBuf};

/// What kind of volume this is, for the icon and the default role.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VolumeKind {
    /// The volume holding the user's home folder ("This PC").
    Home,
    /// Another fixed disk inside the computer.
    Internal,
    /// A USB stick, SD card or external drive the system reports as
    /// removable.
    Removable,
    /// A drive mounted where the system puts plugged-in drives (`/Volumes`
    /// on macOS, `/media` and `/run/media` on Linux) that the system does
    /// not report as removable, or that QFO cannot ask about: shown as an
    /// external drive, without claiming it can be unplugged (finding R10).
    External,
    /// A phone or player reached over MTP (see [`crate::phone`]): not a
    /// mounted file system.
    Phone,
}

/// One mounted volume.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Volume {
    /// A stable id derived from the mount point (the same drive mounted at
    /// the same place keeps its id while it stays plugged in).
    pub id: String,
    /// A display name: the volume label, or the last part of the mount point.
    pub name: String,
    /// Where the volume is mounted (for the home volume: the home folder).
    #[serde(skip)]
    pub mount: PathBuf,
    /// The file system type as the platform names it ("exfat", "NTFS", ...).
    pub fs: String,
    pub total_bytes: u64,
    pub free_bytes: u64,
    pub kind: VolumeKind,
}

/// FNV-1a over the mount point: short, stable and dependency free. The id
/// only has to tell the currently mounted volumes apart.
pub fn volume_id(mount: &Path) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in mount.as_os_str().as_encoded_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    format!("v{h:016x}")
}

/// The volume whose mount point is the longest prefix of `path`.
///
/// Queue entries are canonical paths. On Windows those start with `\\?\`
/// (`\\?\E:\Music\a.mp3`) while drive roots do not (`E:\`), and
/// `Path::starts_with` treats the two prefixes as different, so both sides
/// are compared without it ([`comparable_path`]).
pub fn volume_for<'a>(path: &Path, volumes: &'a [Volume]) -> Option<&'a Volume> {
    let path = comparable_path(path);
    volumes
        .iter()
        .filter(|v| path.starts_with(comparable_path(&v.mount)))
        .max_by_key(|v| v.mount.as_os_str().len())
}

/// `path` without the verbatim prefix of a Windows drive path
/// (`\\?\C:\Music` gives `C:\Music`), so it compares with mount points and
/// drive roots; unchanged on other platforms and for other paths.
pub fn comparable_path(path: &Path) -> Cow<'_, Path> {
    if cfg!(windows) {
        if let Some(rest) = path.to_str().and_then(strip_verbatim_disk) {
            return Cow::Owned(rest.into());
        }
    }
    Cow::Borrowed(path)
}

/// The text of `\\?\X:...` without `\\?\`; `None` for any other path
/// (`\\?\UNC\...` is a network path and keeps its prefix).
fn strip_verbatim_disk(path: &str) -> Option<&str> {
    let rest = path.strip_prefix(r"\\?\")?;
    let b = rest.as_bytes();
    (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b.len() == 2 || b[2] == b'\\'))
        .then_some(rest)
}

/// The user's Music folder, where "Browse music" on "This computer" starts
/// (finding R4): the Music known folder on Windows, `XDG_MUSIC_DIR` on
/// Linux, `~/Music` on macOS. `None` if there is none.
pub fn music_folder() -> Option<PathBuf> {
    platform::music_folder().filter(|m| m.is_dir())
}

/// `XDG_MUSIC_DIR` from `user-dirs.dirs` text: `"$HOME/..."` or an
/// absolute path. A value equal to the home folder means "not set" (the
/// XDG convention for a disabled folder).
pub fn xdg_music_dir(user_dirs: &str, home: &Path) -> Option<PathBuf> {
    let line = user_dirs
        .lines()
        .map(str::trim)
        .filter(|l| !l.starts_with('#'))
        .find_map(|l| l.strip_prefix("XDG_MUSIC_DIR="))?;
    let v = line.trim().strip_prefix('"')?.strip_suffix('"')?;
    if v.contains("..") || v.contains('\\') {
        return None;
    }
    let p = match v.strip_prefix("$HOME") {
        Some(rest) => home.join(rest.trim_start_matches('/')),
        None if v.starts_with('/') => PathBuf::from(v),
        None => return None,
    };
    (p != home && p.is_absolute()).then_some(p)
}

/// The kind of a Linux mount: removable only if the block device says so;
/// other drives under the desktop's mount folders are external.
pub fn linux_kind(removable: bool, mount_point: &Path) -> VolumeKind {
    if removable {
        VolumeKind::Removable
    } else if mount_point.starts_with("/media") || mount_point.starts_with("/run/media") {
        VolumeKind::External
    } else {
        VolumeKind::Internal
    }
}

/// Lists the mounted plain drives, home volume first.
pub fn list_volumes() -> Vec<Volume> {
    let mut v = platform::list();
    v.sort_by(|a, b| {
        rank(a.kind)
            .cmp(&rank(b.kind))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    v
}

fn rank(k: VolumeKind) -> u8 {
    match k {
        VolumeKind::Home => 0,
        VolumeKind::Removable => 1,
        VolumeKind::External => 2,
        VolumeKind::Internal => 3,
        VolumeKind::Phone => 4,
    }
}

// ------------------------------------------------------------------ Linux

/// One parsed line of `/proc/self/mountinfo`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountInfo {
    /// `major:minor` of the device.
    pub dev: String,
    pub mount_point: PathBuf,
    pub fs_type: String,
    pub source: String,
}

/// Undoes mountinfo's octal escapes (`\040` for a space and so on).
pub fn unescape_mount(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\'
            && i + 3 < b.len()
            && b[i + 1..i + 4].iter().all(|c| (b'0'..=b'7').contains(c))
        {
            let v = (b[i + 1] - b'0') as u32 * 64
                + (b[i + 2] - b'0') as u32 * 8
                + (b[i + 3] - b'0') as u32;
            if let Ok(byte) = u8::try_from(v) {
                out.push(byte);
                i += 4;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Parses `/proc/self/mountinfo` text. Malformed lines are skipped.
pub fn parse_mountinfo(text: &str) -> Vec<MountInfo> {
    let mut out = Vec::new();
    for line in text.lines() {
        let Some((left, right)) = line.split_once(" - ") else {
            continue;
        };
        let l: Vec<&str> = left.split(' ').collect();
        let r: Vec<&str> = right.split(' ').collect();
        if l.len() < 5 || r.len() < 2 {
            continue;
        }
        out.push(MountInfo {
            dev: l[2].to_string(),
            mount_point: PathBuf::from(unescape_mount(l[4])),
            fs_type: r[0].to_string(),
            source: unescape_mount(r[1]),
        });
    }
    out
}

/// File systems that never hold the user's music.
const PSEUDO_FS: &[&str] = &[
    "proc",
    "sysfs",
    "devtmpfs",
    "devpts",
    "tmpfs",
    "cgroup",
    "cgroup2",
    "securityfs",
    "pstore",
    "bpf",
    "debugfs",
    "tracefs",
    "configfs",
    "fusectl",
    "mqueue",
    "hugetlbfs",
    "autofs",
    "binfmt_misc",
    "efivarfs",
    "rpc_pipefs",
    "nsfs",
    "overlay",
    "squashfs",
    "ramfs",
    "fuse.portal",
    "fuse.gvfsd-fuse",
];

/// Network file systems: QFO never reads from or writes to other computers.
const NETWORK_FS: &[&str] = &[
    "nfs",
    "nfs4",
    "cifs",
    "smb3",
    "smbfs",
    "sshfs",
    "fuse.sshfs",
    "9p",
    "afs",
    "ceph",
    "glusterfs",
    "davfs",
    "fuse.rclone",
];

/// Prefixes under which desktop Linux mounts user drives.
const USER_MOUNT_PREFIXES: &[&str] = &["/media/", "/run/media/", "/mnt/"];

/// Picks the mounts QFO shows (before the home volume is added): local file
/// systems under the user mount folders, or on removable block devices.
/// Bind mounts of the same device keep one mount point: one under the user
/// mount folders if there is one, else the shortest.
pub fn filter_mounts(mounts: &[MountInfo], is_removable: &dyn Fn(&str) -> bool) -> Vec<MountInfo> {
    let mut picked: Vec<MountInfo> = Vec::new();
    for m in mounts {
        let fs = m.fs_type.as_str();
        if PSEUDO_FS.contains(&fs) || NETWORK_FS.contains(&fs) || fs.starts_with("nfs") {
            continue;
        }
        let mp = m.mount_point.to_string_lossy();
        let under_user = USER_MOUNT_PREFIXES.iter().any(|p| mp.starts_with(p));
        let removable = m.source.starts_with("/dev/") && is_removable(&m.dev);
        if !(under_user || removable) {
            continue;
        }
        let score = |m: &MountInfo| {
            let user = USER_MOUNT_PREFIXES
                .iter()
                .any(|p| m.mount_point.to_string_lossy().starts_with(p));
            (!user, m.mount_point.as_os_str().len())
        };
        if let Some(existing) = picked
            .iter_mut()
            .find(|p| p.dev == m.dev && !m.dev.starts_with("0:"))
        {
            if score(m) < score(existing) {
                *existing = m.clone();
            }
            continue;
        }
        picked.push(m.clone());
    }
    picked
}

/// A display name for a mount point: its last component.
pub fn mount_name(mount: &Path) -> String {
    mount
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| mount.to_string_lossy().into_owned())
}

#[cfg(unix)]
mod unix {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    /// (total, free-for-the-user) bytes of the file system holding `path`.
    pub fn sizes(path: &Path) -> Option<(u64, u64)> {
        let c = CString::new(path.as_os_str().as_bytes()).ok()?;
        // SAFETY: `c` is a valid NUL-terminated string; `st` is a zeroed
        // statvfs that the call fills in.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let rc = unsafe { libc::statvfs(c.as_ptr(), &mut st) };
        if rc != 0 {
            return None;
        }
        #[allow(clippy::unnecessary_cast)]
        let frsize = st.f_frsize as u64;
        #[allow(clippy::unnecessary_cast)]
        Some((
            (st.f_blocks as u64).saturating_mul(frsize),
            (st.f_bavail as u64).saturating_mul(frsize),
        ))
    }

    /// The home folder, if set and absolute.
    pub fn home() -> Option<std::path::PathBuf> {
        let h = std::path::PathBuf::from(std::env::var_os("HOME")?);
        h.is_absolute().then_some(h)
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use super::*;

    pub fn music_folder() -> Option<PathBuf> {
        let home = unix::home()?;
        let config = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|c| c.is_absolute())
            .unwrap_or_else(|| home.join(".config"));
        std::fs::read_to_string(config.join("user-dirs.dirs"))
            .ok()
            .and_then(|t| xdg_music_dir(&t, &home))
            .filter(|m| m.is_dir())
            .or_else(|| Some(home.join("Music")))
    }

    fn removable(dev: &str) -> bool {
        // /sys/dev/block/MAJ:MIN is the device (or partition); a partition's
        // `removable` flag lives on its parent disk.
        if !dev.bytes().all(|c| c.is_ascii_digit() || c == b':') {
            return false;
        }
        let base = PathBuf::from("/sys/dev/block").join(dev);
        for p in [base.join("removable"), base.join("../removable")] {
            if let Ok(s) = std::fs::read_to_string(p) {
                return s.trim() == "1";
            }
        }
        false
    }

    pub fn list() -> Vec<Volume> {
        let mut out = Vec::new();
        let text = std::fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
        let mounts = parse_mountinfo(&text);
        let home = unix::home();
        let home_dev = home.as_ref().and_then(|h| {
            mounts
                .iter()
                .filter(|m| h.starts_with(&m.mount_point))
                .max_by_key(|m| m.mount_point.as_os_str().len())
                .map(|m| (m.dev.clone(), m.fs_type.clone()))
        });
        if let Some(h) = &home {
            if let Some((total, free)) = unix::sizes(h) {
                out.push(Volume {
                    id: "home".to_string(),
                    name: "This computer".to_string(),
                    mount: h.clone(),
                    fs: home_dev.as_ref().map(|d| d.1.clone()).unwrap_or_default(),
                    total_bytes: total,
                    free_bytes: free,
                    kind: VolumeKind::Home,
                });
            }
        }
        for m in filter_mounts(&mounts, &removable) {
            if home.as_ref().is_some_and(|h| h.starts_with(&m.mount_point)) {
                continue; // the home volume is already listed
            }
            let Some((total, free)) = unix::sizes(&m.mount_point) else {
                continue;
            };
            out.push(Volume {
                id: volume_id(&m.mount_point),
                name: mount_name(&m.mount_point),
                fs: m.fs_type.clone(),
                total_bytes: total,
                free_bytes: free,
                kind: linux_kind(removable(&m.dev), &m.mount_point),
                mount: m.mount_point,
            });
        }
        out
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use super::*;

    pub fn music_folder() -> Option<PathBuf> {
        unix::home().map(|h| h.join("Music"))
    }
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    struct Stat {
        fs: String,
        local: bool,
        root: bool,
    }

    fn stat(path: &Path) -> Option<Stat> {
        let c = CString::new(path.as_os_str().as_bytes()).ok()?;
        // SAFETY: `c` is NUL-terminated; `st` is a zeroed statfs the call fills.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let mut st: libc::statfs = unsafe { std::mem::zeroed() };
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let rc = unsafe { libc::statfs(c.as_ptr(), &mut st) };
        if rc != 0 {
            return None;
        }
        let name = |a: &[libc::c_char]| -> String {
            let b: Vec<u8> = a
                .iter()
                .take_while(|&&c| c != 0)
                .map(|&c| c as u8)
                .collect();
            String::from_utf8_lossy(&b).into_owned()
        };
        Some(Stat {
            fs: name(&st.f_fstypename),
            local: (st.f_flags & libc::MNT_LOCAL as u32) != 0,
            root: name(&st.f_mntonname) == "/",
        })
    }

    pub fn list() -> Vec<Volume> {
        let mut out = Vec::new();
        if let Some(h) = unix::home() {
            if let (Some((total, free)), Some(s)) = (unix::sizes(&h), stat(&h)) {
                out.push(Volume {
                    id: "home".to_string(),
                    name: "This Mac".to_string(),
                    mount: h,
                    fs: s.fs,
                    total_bytes: total,
                    free_bytes: free,
                    kind: VolumeKind::Home,
                });
            }
        }
        let Ok(rd) = std::fs::read_dir("/Volumes") else {
            return out;
        };
        for e in rd.flatten() {
            let p = e.path();
            // The boot volume appears as a link to "/": the home entry covers it.
            if e.file_type().map(|t| t.is_symlink()).unwrap_or(true) {
                continue;
            }
            let Some(s) = stat(&p) else { continue };
            if !s.local || s.root {
                continue;
            }
            let Some((total, free)) = unix::sizes(&p) else {
                continue;
            };
            out.push(Volume {
                id: volume_id(&p),
                name: mount_name(&p),
                fs: s.fs,
                total_bytes: total,
                free_bytes: free,
                // Nothing here tells a USB stick from a disk in a dock.
                kind: VolumeKind::External,
                mount: p,
            });
        }
        out
    }
}

#[cfg(windows)]
mod platform {
    use super::*;
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::Storage::FileSystem::{
        GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDriveStringsW, GetVolumeInformationW,
    };
    use windows_sys::Win32::System::Diagnostics::Debug::{
        SetThreadErrorMode, SEM_FAILCRITICALERRORS, SEM_NOOPENFILEERRORBOX,
    };

    // GetDriveTypeW results (winbase.h).
    const DRIVE_REMOVABLE: u32 = 2;
    const DRIVE_FIXED: u32 = 3;
    const DRIVE_CDROM: u32 = 5;
    const DRIVE_RAMDISK: u32 = 6;

    fn from_wide(w: &[u16]) -> String {
        let end = w.iter().position(|&c| c == 0).unwrap_or(w.len());
        std::ffi::OsString::from_wide(&w[..end])
            .to_string_lossy()
            .into_owned()
    }

    /// The user's Music folder (the known folder, which may be moved or
    /// redirected, for example into OneDrive).
    pub fn music_folder() -> Option<PathBuf> {
        use windows_sys::Win32::System::Com::CoTaskMemFree;
        use windows_sys::Win32::UI::Shell::{FOLDERID_Music, SHGetKnownFolderPath};
        let mut p: windows_sys::core::PWSTR = std::ptr::null_mut();
        // SAFETY: `p` is a valid out pointer; flags 0 and a null token ask
        // for the current user's folder without creating it.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let hr = unsafe { SHGetKnownFolderPath(&FOLDERID_Music, 0, std::ptr::null_mut(), &mut p) };
        let out = if hr >= 0 && !p.is_null() {
            // SAFETY: on success `p` is a NUL-terminated string from the shell.
            // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
            let len = unsafe { (0..).take_while(|&i| *p.add(i) != 0).count() };
            // SAFETY: `p` holds `len` u16s before the NUL.
            // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
            let w = unsafe { std::slice::from_raw_parts(p, len) };
            Some(PathBuf::from(std::ffi::OsString::from_wide(w)))
        } else {
            None
        };
        // SAFETY: the shell allocated `p` (or it is null); freed once.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        unsafe { CoTaskMemFree(p as *const core::ffi::c_void) };
        out.filter(|m| m.is_absolute())
    }

    /// Restores the thread error mode when dropped.
    struct ErrorMode(u32);

    impl Drop for ErrorMode {
        fn drop(&mut self) {
            // SAFETY: restoring the previous mode; the out pointer may be null.
            // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
            unsafe { SetThreadErrorMode(self.0, std::ptr::null_mut()) };
        }
    }

    pub fn list() -> Vec<Volume> {
        // An empty card reader must not pop up "There is no disk in the drive".
        let mut old = 0u32;
        // SAFETY: `old` is a valid out pointer.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        unsafe { SetThreadErrorMode(SEM_FAILCRITICALERRORS | SEM_NOOPENFILEERRORBOX, &mut old) };
        let _restore = ErrorMode(old);

        let mut buf = [0u16; 512];
        // SAFETY: `buf` holds `buf.len()` u16s.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let n = unsafe { GetLogicalDriveStringsW(buf.len() as u32, buf.as_mut_ptr()) } as usize;
        if n == 0 || n > buf.len() {
            return Vec::new();
        }
        let home = std::env::var_os("USERPROFILE")
            .map(PathBuf::from)
            .filter(|h| h.is_absolute());
        let mut out = Vec::new();
        for root in buf[..n].split(|&c| c == 0).filter(|s| !s.is_empty()) {
            let mut root_z: Vec<u16> = root.to_vec();
            root_z.push(0);
            // SAFETY: `root_z` is NUL-terminated.
            // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
            let ty = unsafe { GetDriveTypeW(root_z.as_ptr()) };
            if !matches!(
                ty,
                DRIVE_REMOVABLE | DRIVE_FIXED | DRIVE_CDROM | DRIVE_RAMDISK
            ) {
                continue; // network, unknown or no root folder
            }
            let mut label = [0u16; 261];
            let mut fs = [0u16; 64];
            // SAFETY: `root_z` is NUL-terminated; the buffers hold the given
            // lengths; unused outputs are null.
            // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
            let ok = unsafe {
                GetVolumeInformationW(
                    root_z.as_ptr(),
                    label.as_mut_ptr(),
                    label.len() as u32,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    fs.as_mut_ptr(),
                    fs.len() as u32,
                )
            };
            if ok == 0 {
                continue; // no media (empty card reader or drive)
            }
            let (mut free, mut total) = (0u64, 0u64);
            // SAFETY: `root_z` is NUL-terminated; out pointers are valid or null.
            // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
            let ok = unsafe {
                GetDiskFreeSpaceExW(root_z.as_ptr(), &mut free, &mut total, std::ptr::null_mut())
            };
            if ok == 0 {
                continue;
            }
            let root_s = from_wide(root);
            let letter = root_s.trim_end_matches('\\').to_string();
            let mount = PathBuf::from(&root_s);
            let label = from_wide(&label);
            let is_home = home.as_ref().is_some_and(|h| h.starts_with(&mount));
            let kind = if is_home {
                VolumeKind::Home
            } else if ty == DRIVE_FIXED || ty == DRIVE_RAMDISK {
                VolumeKind::Internal
            } else {
                VolumeKind::Removable
            };
            let name = match (is_home, label.is_empty()) {
                (true, _) => format!("This PC ({letter})"),
                (false, true) => format!("Local Disk ({letter})"),
                (false, false) => format!("{label} ({letter})"),
            };
            // As on Linux and macOS, the home volume stands for the user's
            // own folder, not the whole drive (finding R4): Browse starts
            // there, and only files inside it count as "This PC".
            let mount = match (&home, is_home) {
                (Some(h), true) => h.clone(),
                _ => mount,
            };
            out.push(Volume {
                id: if is_home {
                    "home".to_string()
                } else {
                    volume_id(&mount)
                },
                name,
                fs: from_wide(&fs),
                total_bytes: total,
                free_bytes: free,
                kind,
                mount,
            });
        }
        out
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
mod platform {
    use super::*;

    pub fn music_folder() -> Option<PathBuf> {
        None
    }

    pub fn list() -> Vec<Volume> {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {

    /// R10: only a device that says it is removable is called removable.
    #[test]
    fn kinds_claim_removable_only_with_proof() {
        assert_eq!(linux_kind(true, Path::new("/mnt/x")), VolumeKind::Removable);
        assert_eq!(
            linux_kind(true, Path::new("/media/a/SD")),
            VolumeKind::Removable
        );
        assert_eq!(
            linux_kind(false, Path::new("/media/a/Disk")),
            VolumeKind::External
        );
        assert_eq!(
            linux_kind(false, Path::new("/run/media/a/Disk")),
            VolumeKind::External
        );
        assert_eq!(
            linux_kind(false, Path::new("/mnt/data")),
            VolumeKind::Internal
        );
        assert_eq!(
            linux_kind(false, Path::new("/mediafiles")),
            VolumeKind::Internal
        );
    }

    /// R4: "Browse music" starts in the user's own Music folder, also when
    /// it is renamed (another language) or moved.
    // XDG paths are Unix paths; `/home/alex` is not absolute on Windows.
    #[cfg(unix)]
    #[test]
    fn xdg_music_folder() {
        let home = Path::new("/home/alex");
        let dirs = "# written by xdg-user-dirs-update\n\
                    XDG_DESKTOP_DIR=\"$HOME/Desktop\"\n\
                    XDG_MUSIC_DIR=\"$HOME/Musik\"\n";
        assert_eq!(
            xdg_music_dir(dirs, home),
            Some(PathBuf::from("/home/alex/Musik"))
        );
        assert_eq!(
            xdg_music_dir("XDG_MUSIC_DIR=\"/data/music\"", home),
            Some(PathBuf::from("/data/music"))
        );
        for bad in [
            "XDG_MUSIC_DIR=\"$HOME/\"",
            "XDG_MUSIC_DIR=\"$HOME\"",
            "XDG_MUSIC_DIR=\"relative\"",
            "XDG_MUSIC_DIR=\"$HOME/../bob\"",
            "#XDG_MUSIC_DIR=\"$HOME/Music\"",
            "XDG_MUSIC_DIR=$HOME/Music",
            "",
        ] {
            assert_eq!(xdg_music_dir(bad, home), None, "{bad}");
        }
        // Whatever the platform answers is a real, absolute folder.
        if let Some(m) = music_folder() {
            assert!(m.is_absolute() && m.is_dir());
        }
    }

    use super::*;

    const MOUNTINFO: &str = "\
22 1 8:2 / / rw,relatime shared:1 - ext4 /dev/sda2 rw
23 22 0:21 / /proc rw,nosuid - proc proc rw
24 22 0:5 / /dev rw - devtmpfs udev rw
30 22 8:17 / /media/alex/SANDISK\\040USB rw,nosuid shared:5 - exfat /dev/sdb1 rw
31 22 8:33 / /run/media/alex/Backup rw shared:6 - ntfs3 /dev/sdc1 rw
32 22 8:49 / /srv/card rw - vfat /dev/sdd1 rw
33 22 0:50 / /mnt/nas rw - nfs4 nas:/music rw
34 22 8:17 / /home/alex/usb-bind rw - exfat /dev/sdb1 rw
35 22 7:3 / /snap/core/1 ro - squashfs /dev/loop3 ro
36 22 8:65 / /mnt/data rw - ext4 /dev/sde1 rw
garbage line without separator
";

    #[test]
    fn parses_and_unescapes_mountinfo() {
        let m = parse_mountinfo(MOUNTINFO);
        assert_eq!(m.len(), 10);
        assert_eq!(m[3].mount_point, PathBuf::from("/media/alex/SANDISK USB"));
        assert_eq!(m[3].fs_type, "exfat");
        assert_eq!(m[3].dev, "8:17");
        assert_eq!(unescape_mount("a\\011b\\134c"), "a\tb\\c");
        assert_eq!(unescape_mount("trailing\\04"), "trailing\\04");
        assert_eq!(unescape_mount("\\777x"), "\\777x");
    }

    #[test]
    fn keeps_user_and_removable_mounts_only() {
        let m = parse_mountinfo(MOUNTINFO);
        let removable = |dev: &str| dev == "8:49" || dev == "8:17";
        let picked: Vec<String> = filter_mounts(&m, &removable)
            .iter()
            .map(|m| m.mount_point.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            picked,
            vec![
                "/media/alex/SANDISK USB",
                "/run/media/alex/Backup",
                "/srv/card",
                "/mnt/data"
            ]
        );
    }

    #[test]
    fn ids_are_stable_and_distinct() {
        let a = volume_id(Path::new("/media/a"));
        assert_eq!(a, volume_id(Path::new("/media/a")));
        assert_ne!(a, volume_id(Path::new("/media/b")));
        assert!(a.starts_with('v') && a.len() == 17);
    }

    #[test]
    fn finds_the_longest_mount_for_a_path() {
        let vol = |id: &str, mount: &str| Volume {
            id: id.into(),
            name: id.into(),
            mount: PathBuf::from(mount),
            fs: String::new(),
            total_bytes: 0,
            free_bytes: 0,
            kind: VolumeKind::Internal,
        };
        let vs = vec![vol("home", "/home/alex"), vol("usb", "/home/alex/usb")];
        assert_eq!(
            volume_for(Path::new("/home/alex/usb/x.mp3"), &vs)
                .unwrap()
                .id,
            "usb"
        );
        assert_eq!(
            volume_for(Path::new("/home/alex/Music/x.mp3"), &vs)
                .unwrap()
                .id,
            "home"
        );
        // Component-wise: /home/alexander is not inside /home/alex.
        assert!(volume_for(Path::new("/home/alexander/x.mp3"), &vs).is_none());
    }

    /// Queue paths are canonical: on Windows `\\?\E:\...`, while the drive
    /// is listed as `E:\`. The drive is still found.
    #[test]
    fn verbatim_windows_paths_find_their_drive() {
        assert_eq!(
            strip_verbatim_disk(r"\\?\E:\Music\a.mp3"),
            Some(r"E:\Music\a.mp3")
        );
        assert_eq!(strip_verbatim_disk(r"\\?\e:"), Some("e:"));
        for other in [r"E:\Music", r"\\?\UNC\host\x", r"\\?\", r"\\?\EE:\x", "/x"] {
            assert_eq!(strip_verbatim_disk(other), None, "{other}");
        }
        #[cfg(windows)]
        {
            let vs = vec![
                Volume {
                    id: "c".into(),
                    name: "C".into(),
                    mount: PathBuf::from(r"C:\"),
                    fs: String::new(),
                    total_bytes: 0,
                    free_bytes: 0,
                    kind: VolumeKind::Internal,
                },
                Volume {
                    id: "e".into(),
                    name: "E".into(),
                    mount: PathBuf::from(r"E:\"),
                    fs: String::new(),
                    total_bytes: 0,
                    free_bytes: 0,
                    kind: VolumeKind::Removable,
                },
            ];
            let found = |p: &str| volume_for(Path::new(p), &vs).map(|v| v.id.clone());
            assert_eq!(found(r"\\?\E:\Music\a.mp3").as_deref(), Some("e"));
            assert_eq!(found(r"E:\Music\a.mp3").as_deref(), Some("e"));
            assert_eq!(found(r"\\?\C:\Users\a.mp3").as_deref(), Some("c"));
        }
    }

    #[test]
    fn mount_names() {
        assert_eq!(
            mount_name(Path::new("/media/alex/SANDISK USB")),
            "SANDISK USB"
        );
        assert_eq!(mount_name(Path::new("/")), "/");
    }

    #[test]
    fn lists_volumes_without_panicking() {
        // Real system call: whatever is mounted, the list is sane.
        for v in list_volumes() {
            assert!(!v.id.is_empty() && !v.name.is_empty());
            assert!(v.free_bytes <= v.total_bytes || v.total_bytes == 0);
        }
    }
}
