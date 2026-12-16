//! Destination file system detection and free space.
//!
//! - Windows: `GetVolumePathNameW` + `GetVolumeInformationW`, `GetDiskFreeSpaceExW`.
//! - macOS: `statfs` (`f_fstypename`), `statvfs` for free space.
//! - Linux: `statfs` (`f_type` magic), `/proc/self/mountinfo` for FUSE mounts,
//!   `statvfs` for free space.
//!
//! Like the other platform modules (`srcfile`, `destfs`), it uses `unsafe`
//! only for the calls above through `libc` / `windows-sys`, each with a
//! fixed-size, zero-initialised output buffer (and `gethostname` for
//! [`host_name`]).

use crate::naming::NameLimit;
use serde::{Deserialize, Serialize};
use std::io;
use std::path::Path;

/// The kinds of file system QFO knows the limits of.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FsKind {
    Fat32,
    ExFat,
    Ntfs,
    Ext4,
    Apfs,
    HfsPlus,
    /// A phone or player reached over MTP: its own file system is hidden.
    Mtp,
    Other,
}

impl FsKind {
    /// Maps a file system name from any platform ("vfat", "msdos", "FAT32",
    /// "exFAT", "ntfs3", "ext4", "apfs", "hfs", ...) to a kind.
    pub fn from_name(name: &str) -> FsKind {
        let n = name.trim().to_ascii_lowercase();
        let n = n.strip_prefix("fuse.").unwrap_or(&n);
        match n {
            // "fuse.fusefat": FAT through FUSE (finding C1-L10).
            "vfat" | "msdos" | "fat" | "fat32" | "fat16" | "fat12" | "fusefat" => FsKind::Fat32,
            "exfat" => FsKind::ExFat,
            "ntfs" | "ntfs3" | "ntfs-3g" => FsKind::Ntfs,
            "ext4" | "ext3" | "ext2" => FsKind::Ext4,
            "apfs" => FsKind::Apfs,
            "hfs" | "hfsplus" | "hfs+" => FsKind::HfsPlus,
            "mtp" => FsKind::Mtp,
            _ => FsKind::Other,
        }
    }

    /// The longest file name allowed.
    pub fn name_limit(self) -> NameLimit {
        match self {
            FsKind::Fat32 | FsKind::ExFat | FsKind::Ntfs | FsKind::HfsPlus => {
                NameLimit::Utf16Units(255)
            }
            FsKind::Ext4 | FsKind::Apfs => NameLimit::Utf8Bytes(255),
            // Phones: ext4/f2fs internal storage counts bytes, SD cards
            // (FAT/exFAT) count UTF-16 units.
            FsKind::Mtp | FsKind::Other => NameLimit::Both(255),
        }
    }

    /// The largest file allowed, if the limit matters for music.
    pub fn max_file_size(self) -> Option<u64> {
        match self {
            FsKind::Fat32 => Some(4 * 1024 * 1024 * 1024 - 1),
            _ => None,
        }
    }

    /// Whether names differing only in case clash (assumed for unknown kinds).
    pub fn case_insensitive(self) -> bool {
        !matches!(self, FsKind::Ext4)
    }

    /// The smallest reliable step between modification times, in seconds.
    ///
    /// FAT stores times in 2-second units. exFAT adds a 10 ms field, but many
    /// players (and some file system drivers) read only the 2-second DOS
    /// part, so a 1-second step made neighbouring files tie in pairs
    /// (finding R-H1). Unknown kinds get the safe value too.
    pub fn mtime_step_secs(self) -> u64 {
        match self {
            // Phones show dates to the second, and SD cards are FAT.
            FsKind::Fat32 | FsKind::ExFat | FsKind::Mtp | FsKind::Other => 2,
            _ => 1,
        }
    }
}

/// What QFO found out about a destination.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FsInfo {
    pub kind: FsKind,
    /// The platform's own name for the file system, for the log.
    pub name: String,
    /// Bytes free for the current user, if known.
    pub free_bytes: Option<u64>,
}

impl FsInfo {
    /// Info for a file system that could not be identified.
    pub fn unknown() -> FsInfo {
        FsInfo {
            kind: FsKind::Other,
            name: "unknown".to_string(),
            free_bytes: None,
        }
    }
}

/// Detects the file system holding `path` (an existing folder) and its free space.
pub fn detect(path: &Path) -> io::Result<FsInfo> {
    let name = platform::fs_name(path)?;
    let free_bytes = platform::free_bytes(path).ok();
    Ok(FsInfo {
        kind: FsKind::from_name(&name),
        name,
        free_bytes,
    })
}

/// Free bytes for the current user on the file system holding `path`.
pub fn free_bytes(path: &Path) -> io::Result<u64> {
    platform::free_bytes(path)
}

/// This computer's name (to hide it in the troubleshooting log), if known.
/// Read locally: `gethostname` on Linux and macOS, `COMPUTERNAME` on
/// Windows.
pub fn host_name() -> Option<String> {
    #[cfg(unix)]
    {
        let mut buf = [0u8; 256];
        // SAFETY: `buf` is a valid, writable buffer of the length passed;
        // the call writes at most that many bytes and nothing else.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let rc = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) };
        if rc == 0 {
            let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
            let name = String::from_utf8_lossy(&buf[..end]).trim().to_string();
            if !name.is_empty() {
                return Some(name);
            }
        }
    }
    ["COMPUTERNAME", "HOSTNAME"]
        .iter()
        .filter_map(|k| std::env::var(k).ok())
        .map(|v| v.trim().to_string())
        .find(|v| !v.is_empty())
}

/// Whether `path` names something on this computer. On Windows, network
/// paths (`\\host\share`, `//host/share`, `\\?\UNC\...`) make the system
/// connect to another computer (and send the user's NTLM credentials to
/// it), and device paths (`\\.\`, `\\?\GLOBALROOT`, `\??\`) reach
/// devices and pipes, so QFO refuses them as queue entries, scan roots and
/// destinations; QFO sends nothing over the network. Elsewhere every path
/// is local (a leading `//` is the root folder on Linux and macOS).
pub fn is_local_path(path: &Path) -> bool {
    !cfg!(windows) || windows_path_is_local(&path.as_os_str().to_string_lossy())
}

/// The Windows rule of [`is_local_path`], on a path's text, so it can be
/// tested on every platform. Accepted: anything not starting with two
/// separators or `\??\`, and `\\?\X:\...` (what canonicalising a path on
/// a drive letter gives).
pub fn windows_path_is_local(path: &str) -> bool {
    let p: Vec<char> = path
        .chars()
        .map(|c| if c == '/' { '\\' } else { c })
        .collect();
    if p.starts_with(&['\\', '?', '?', '\\']) {
        return false;
    }
    if !p.starts_with(&['\\', '\\']) {
        return true;
    }
    // Only a verbatim path to a drive letter: \\?\C:\ or \\?\C:
    p.len() >= 6
        && p[2] == '?'
        && p[3] == '\\'
        && p[4].is_ascii_alphabetic()
        && p[5] == ':'
        && (p.len() == 6 || p[6] == '\\')
}

/// Whether a file system type name (from `/proc/self/mountinfo` on Linux
/// or `f_fstypename` on macOS) is a network file system: the files live on
/// another computer, so QFO refuses it (finding R5).
pub fn is_network_fs_name(name: &str) -> bool {
    let n = name.trim().to_ascii_lowercase();
    let n = n
        .strip_prefix("fuse.")
        .or_else(|| n.strip_prefix("fuse3."))
        .unwrap_or(&n);
    matches!(
        n,
        "nfs"
            | "nfs4"
            | "smbfs"
            | "smb3"
            | "cifs"
            | "afpfs"
            | "webdav"
            | "davfs"
            | "davfs2"
            | "sshfs"
            | "ftp"
            | "ftpfs"
            | "curlftpfs"
            | "afs"
            | "ncpfs"
            | "ncp"
            | "ceph"
            | "glusterfs"
            | "lustre"
            | "gvfsd-fuse"
            | "rclone"
            | "s3fs"
            | "9p"
    )
}

/// The drive letter a Windows path starts with (`C:\...`, `\\?\C:\...`).
pub fn windows_drive_letter(path: &str) -> Option<char> {
    let rest = path
        .strip_prefix(r"\\?\")
        .or_else(|| path.strip_prefix("//?/"))
        .unwrap_or(path);
    let mut chars = rest.chars();
    match (chars.next(), chars.next()) {
        (Some(c), Some(':')) if c.is_ascii_alphabetic() => Some(c.to_ascii_uppercase()),
        _ => None,
    }
}

/// The text of a verbatim Windows path to a drive letter without its
/// `\\?\` prefix (`\\?\C:\Music` gives `C:\Music`); `None` for any other
/// path. Canonicalising a path on Windows adds that prefix, while mount
/// points, drive roots and the paths the user chose have none, and
/// `Path::starts_with` treats the two forms as different prefixes.
pub fn strip_verbatim_disk(path: &str) -> Option<&str> {
    let rest = path.strip_prefix(r"\\?\")?;
    let b = rest.as_bytes();
    (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b.len() == 2 || b[2] == b'\\'))
        .then_some(rest)
}

/// `path` in the form used to compare it with mount points: on Windows
/// without the `\\?\X:` verbatim prefix ([`strip_verbatim_disk`]); as is
/// elsewhere.
pub fn comparable_path(path: &Path) -> std::borrow::Cow<'_, Path> {
    if cfg!(windows) {
        if let Some(rest) = path.to_str().and_then(strip_verbatim_disk) {
            return std::borrow::Cow::Owned(rest.into());
        }
    }
    std::borrow::Cow::Borrowed(path)
}

/// The network file systems mounted on this computer, read once without
/// touching any of them (a stalled share can make every call on it hang).
/// On Windows each path's drive letter is asked instead
/// (`GetDriveTypeW`, which does not connect).
#[derive(Debug, Clone, Default)]
pub struct Places {
    /// Mount points of network file systems, and of the local ones inside
    /// them, longest match wins: `(mount point, is network)`.
    mounts: Vec<(std::path::PathBuf, bool)>,
}

impl Places {
    /// Reads this computer's mounts.
    pub fn read() -> Places {
        Places {
            mounts: platform::mounts(),
        }
    }

    /// From `/proc/self/mountinfo` text (Linux), for tests on every platform.
    pub fn from_mountinfo(info: &str) -> Places {
        let mut mounts = Vec::new();
        for line in info.lines() {
            let Some((left, right)) = line.split_once(" - ") else {
                continue;
            };
            let (Some(mount_point), Some(fstype)) =
                (left.split(' ').nth(4), right.split(' ').next())
            else {
                continue;
            };
            mounts.push((
                unescape_mount(mount_point).into(),
                is_network_fs_name(fstype),
            ));
        }
        Places { mounts }
    }

    /// Whether `path` (absolute; checked as written, so pass a canonical
    /// path where links matter) is on a network drive or share.
    pub fn is_network(&self, path: &Path) -> bool {
        if !is_local_path(path) {
            return true;
        }
        // The scan passes canonical paths, which carry `\\?\` on Windows.
        let plain = comparable_path(path);
        let mut best: Option<(usize, bool)> = None;
        for (mount, network) in &self.mounts {
            let mount = comparable_path(mount);
            if plain.starts_with(&mount) {
                let len = mount.as_os_str().len();
                if best.map(|(l, _)| len >= l).unwrap_or(true) {
                    best = Some((len, *network));
                }
            }
        }
        best.map(|(_, n)| n).unwrap_or(false) || platform::on_remote_drive(path)
    }

    /// Refuses a path on a network drive or share with [`ErrorCode::E118`],
    /// naming `what` ("the destination", "this file", ...).
    pub fn check(&self, path: &Path, what: &'static str) -> Result<(), crate::error::QfoError> {
        if self.is_network(path) {
            return Err(crate::error::QfoError::new(
                crate::error::ErrorCode::E118,
                crate::error::Msg::new()
                    .t(what)
                    .t(" '")
                    .folder_path(path)
                    .t(
                    "' is on a network drive or share; QFO works only with drives on this computer",
                ),
            ));
        }
        Ok(())
    }
}

/// Undoes the octal escapes of `/proc/self/mountinfo` (`\040` for a space).
fn unescape_mount(s: &str) -> String {
    s.replace("\\040", " ")
        .replace("\\011", "\t")
        .replace("\\012", "\n")
        .replace("\\134", "\\")
}

#[cfg(unix)]
mod platform {
    use std::ffi::CString;
    use std::io;
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    #[cfg(target_os = "linux")]
    pub fn mounts() -> Vec<(std::path::PathBuf, bool)> {
        std::fs::read_to_string("/proc/self/mountinfo")
            .map(|info| super::Places::from_mountinfo(&info).mounts)
            .unwrap_or_default()
    }

    /// The mounts from `getmntinfo(MNT_NOWAIT)`, which answers from the
    /// kernel's table without asking any file system.
    #[cfg(target_os = "macos")]
    pub fn mounts() -> Vec<(std::path::PathBuf, bool)> {
        use std::os::unix::ffi::OsStrExt;
        let mut buf: *mut libc::statfs = std::ptr::null_mut();
        // SAFETY: getmntinfo stores a pointer to `n` statfs records in a
        // buffer it owns; they are only read below, before any other call.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let n = unsafe { libc::getmntinfo(&mut buf, libc::MNT_NOWAIT) };
        if n <= 0 || buf.is_null() {
            return Vec::new();
        }
        // SAFETY: as above; `buf` holds `n` records.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let all = unsafe { std::slice::from_raw_parts(buf, n as usize) };
        let text = |raw: &[libc::c_char]| -> Vec<u8> {
            raw.iter()
                .take_while(|&&c| c != 0)
                .map(|&c| c as u8)
                .collect()
        };
        all.iter()
            .map(|st| {
                let on = text(&st.f_mntonname);
                let kind = text(&st.f_fstypename);
                (
                    std::path::PathBuf::from(std::ffi::OsStr::from_bytes(&on)),
                    super::is_network_fs_name(&String::from_utf8_lossy(&kind)),
                )
            })
            .collect()
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    pub fn mounts() -> Vec<(std::path::PathBuf, bool)> {
        Vec::new()
    }

    pub fn on_remote_drive(_path: &Path) -> bool {
        false
    }

    fn c_path(path: &Path) -> io::Result<CString> {
        CString::new(path.as_os_str().as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains a NUL byte"))
    }

    pub fn free_bytes(path: &Path) -> io::Result<u64> {
        let c = c_path(path)?;
        // SAFETY: `c` is a valid NUL-terminated string; `st` is a zeroed
        // statvfs that the call fills in.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let rc = unsafe { libc::statvfs(c.as_ptr(), &mut st) };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        #[allow(clippy::unnecessary_cast)]
        Ok((st.f_bavail as u64).saturating_mul(st.f_frsize as u64))
    }

    #[cfg(target_os = "macos")]
    pub fn fs_name(path: &Path) -> io::Result<String> {
        let c = c_path(path)?;
        // SAFETY: as above, with statfs.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let mut st: libc::statfs = unsafe { std::mem::zeroed() };
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let rc = unsafe { libc::statfs(c.as_ptr(), &mut st) };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        let bytes: Vec<u8> = st
            .f_fstypename
            .iter()
            .take_while(|&&c| c != 0)
            .map(|&c| c as u8)
            .collect();
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    #[cfg(target_os = "linux")]
    pub fn fs_name(path: &Path) -> io::Result<String> {
        let c = c_path(path)?;
        // SAFETY: as above, with statfs.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let mut st: libc::statfs = unsafe { std::mem::zeroed() };
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let rc = unsafe { libc::statfs(c.as_ptr(), &mut st) };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        #[allow(clippy::unnecessary_cast)]
        let magic = st.f_type as u64;
        let name = match magic {
            0x4d44 => "vfat",
            0x2011_BAB0 => "exfat",
            0x5346_544e | 0x7366_746e => "ntfs",
            0xEF53 => "ext4",
            0x482b => "hfsplus",
            0x6573_5546 => return Ok(fuse_name(path).unwrap_or_else(|| "fuse".to_string())),
            other => return Ok(format!("0x{other:x}")),
        };
        Ok(name.to_string())
    }

    /// For FUSE mounts, the file system type from `/proc/self/mountinfo`
    /// (such as "fuse.exfat" or "fuseblk").
    #[cfg(target_os = "linux")]
    fn fuse_name(path: &Path) -> Option<String> {
        let canonical = std::fs::canonicalize(path).ok()?;
        let info = std::fs::read_to_string("/proc/self/mountinfo").ok()?;
        super::best_mount(&info, &canonical)
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    pub fn fs_name(_path: &Path) -> io::Result<String> {
        Ok("unknown".to_string())
    }
}

/// Finds the file system type of the longest mount point containing `path`
/// in `/proc/self/mountinfo` text.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn best_mount(mountinfo: &str, path: &Path) -> Option<String> {
    let mut best: Option<(usize, String)> = None;
    for line in mountinfo.lines() {
        let Some((left, right)) = line.split_once(" - ") else {
            continue;
        };
        let (Some(mount_point), Some(fstype)) = (left.split(' ').nth(4), right.split(' ').next())
        else {
            continue;
        };
        let mount_point = mount_point.replace("\\040", " ").replace("\\011", "\t");
        let fstype = fstype.to_string();
        if path.starts_with(&mount_point) {
            let len = mount_point.len();
            if best.as_ref().map(|(l, _)| len >= *l).unwrap_or(true) {
                best = Some((len, fstype));
            }
        }
    }
    best.map(|(_, t)| t)
}

#[cfg(windows)]
mod platform {
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use windows_sys::Win32::Storage::FileSystem::{
        GetDiskFreeSpaceExW, GetVolumeInformationW, GetVolumePathNameW,
    };

    pub fn mounts() -> Vec<(std::path::PathBuf, bool)> {
        Vec::new()
    }

    /// Whether the path's drive letter is a mapped network drive. Asks only
    /// the local drive table (no connection is made).
    pub fn on_remote_drive(path: &Path) -> bool {
        const DRIVE_REMOTE: u32 = 4;
        let Some(letter) = super::windows_drive_letter(&path.as_os_str().to_string_lossy()) else {
            return false;
        };
        let root: Vec<u16> = format!("{letter}:\\")
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        // SAFETY: `root` is NUL-terminated.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        unsafe {
            windows_sys::Win32::Storage::FileSystem::GetDriveTypeW(root.as_ptr()) == DRIVE_REMOTE
        }
    }

    fn wide(path: &Path) -> Vec<u16> {
        path.as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    pub fn free_bytes(path: &Path) -> io::Result<u64> {
        let w = wide(path);
        let mut free: u64 = 0;
        // SAFETY: `w` is NUL-terminated; the out pointers are valid or null.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let ok = unsafe {
            GetDiskFreeSpaceExW(
                w.as_ptr(),
                &mut free,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(free)
    }

    pub fn fs_name(path: &Path) -> io::Result<String> {
        let w = wide(path);
        let mut root = [0u16; 1024];
        // SAFETY: `w` is NUL-terminated; `root` holds `root.len()` u16s.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let ok = unsafe { GetVolumePathNameW(w.as_ptr(), root.as_mut_ptr(), root.len() as u32) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut name = [0u16; 64];
        // SAFETY: `root` is NUL-terminated by the previous call; `name` holds
        // `name.len()` u16s; unused outputs are null.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let ok = unsafe {
            GetVolumeInformationW(
                root.as_ptr(),
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                name.as_mut_ptr(),
                name.len() as u32,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        let end = name.iter().position(|&c| c == 0).unwrap_or(name.len());
        Ok(String::from_utf16_lossy(&name[..end]))
    }
}

#[cfg(test)]
mod local_path_tests {
    use super::*;

    /// UNC: network and device paths are never local on Windows; the rule
    /// itself is checked on every platform.
    #[test]
    fn network_and_device_paths_are_refused() {
        for bad in [
            r"\\host\share\x.mp3",
            "//host/share/x.mp3",
            r"\/host\share",
            r"\\?\UNC\host\share\x.mp3",
            r"\\?\unc\host\share",
            r"\\.\pipe\x",
            r"\\.\C:\x.mp3",
            r"\\?\GLOBALROOT\Device\Mup\host\share\x.mp3",
            r"\\?\Volume{0}\x.mp3",
            r"\??\UNC\host\share\x.mp3",
            r"\??\C:\x.mp3",
            r"\\?\",
            r"\\?\CC:\x.mp3",
            r"\\",
        ] {
            assert!(!windows_path_is_local(bad), "{bad}");
        }
        for good in [
            r"C:\Music\x.mp3",
            "C:/Music/x.mp3",
            r"\\?\C:\Music\x.mp3",
            r"\\?\d:",
            r"\Music\x.mp3",
            "relative.mp3",
        ] {
            assert!(windows_path_is_local(good), "{good}");
        }
        assert_eq!(
            is_local_path(Path::new(r"\\host\share\x.mp3")),
            !cfg!(windows)
        );
        assert!(is_local_path(Path::new("/music/x.mp3")));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn host_name_is_read_locally() {
        let h = host_name().expect("a host name");
        assert!(!h.is_empty() && !h.contains('\0'));
    }

    /// A canonical Windows path (`\\?\C:\...`) is compared with mount
    /// points and drive roots written without the prefix.
    #[test]
    fn verbatim_disk_prefixes_are_stripped() {
        assert_eq!(
            strip_verbatim_disk(r"\\?\C:\Music\a.mp3"),
            Some(r"C:\Music\a.mp3")
        );
        assert_eq!(strip_verbatim_disk(r"\\?\d:"), Some("d:"));
        assert_eq!(strip_verbatim_disk(r"\\?\d:\"), Some(r"d:\"));
        for other in [
            r"C:\Music",
            r"\\?\UNC\host\share",
            r"\\?\CC:\x",
            r"\\?\",
            r"\\host\share",
            "/tmp/x",
        ] {
            assert_eq!(strip_verbatim_disk(other), None, "{other}");
        }
        #[cfg(windows)]
        {
            let info = "40 22 0:40 / C:\\Users\\me\\nas rw - nfs4 host:/music rw\n";
            let p = Places::from_mountinfo(info);
            assert!(p.is_network(Path::new(r"\\?\C:\Users\me\nas\a.mp3")));
            assert!(p.is_network(Path::new(r"C:\Users\me\nas\a.mp3")));
            assert!(!p.is_network(Path::new(r"\\?\C:\Users\me\local\a.mp3")));
        }
    }

    /// R5: network file systems are found by type, longest mount wins, and
    /// paths are compared as written.
    #[test]
    fn network_mounts_are_found() {
        for n in [
            "nfs",
            "nfs4",
            "cifs",
            "smbfs",
            "smb3",
            "afpfs",
            "webdav",
            "fuse.sshfs",
            "sshfs",
            "davfs",
            "9p",
        ] {
            assert!(is_network_fs_name(n), "{n}");
        }
        for n in [
            "ext4",
            "vfat",
            "fuseblk",
            "fuse.exfat",
            "apfs",
            "msdos",
            "tmpfs",
            "btrfs",
        ] {
            assert!(!is_network_fs_name(n), "{n}");
        }
        let info = "\
22 1 8:1 / / rw,relatime shared:1 - ext4 /dev/sda1 rw
40 22 0:40 / /mnt/nas rw,relatime shared:2 - nfs4 host:/music rw
41 40 7:0 / /mnt/nas/local rw shared:3 - ext4 /dev/loop0 rw
42 22 0:41 / /media/me/My\\040Share rw - cifs //host/share rw
43 22 0:42 / /home/me/remote rw - fuse.sshfs me@host:/ rw
44 22 8:17 / /media/me/USB rw - vfat /dev/sdb1 rw
";
        let p = Places::from_mountinfo(info);
        assert!(p.is_network(Path::new("/mnt/nas")));
        assert!(p.is_network(Path::new("/mnt/nas/Album/x.mp3")));
        assert!(!p.is_network(Path::new("/mnt/nas/local/x.mp3")));
        assert!(!p.is_network(Path::new("/mnt/nasty/x.mp3")));
        assert!(p.is_network(Path::new("/media/me/My Share/x.mp3")));
        assert!(p.is_network(Path::new("/home/me/remote/Music")));
        assert!(!p.is_network(Path::new("/home/me/Music")));
        assert!(!p.is_network(Path::new("/media/me/USB/Music")));
        let e = p
            .check(Path::new("/mnt/nas/Music"), "The destination")
            .unwrap_err();
        assert_eq!(e.code, crate::error::ErrorCode::E118);
        assert!(p
            .check(Path::new("/media/me/USB"), "The destination")
            .is_ok());
        // Without any mounts known, only the network-path rule applies.
        assert!(!Places::default().is_network(Path::new("/x")));
        assert_eq!(
            Places::default().is_network(Path::new(r"\\host\share")),
            cfg!(windows)
        );
        // The real table can be read.
        let _ = Places::read().is_network(Path::new("/"));
    }

    #[test]
    fn windows_drive_letters() {
        assert_eq!(windows_drive_letter(r"z:\Music"), Some('Z'));
        assert_eq!(windows_drive_letter(r"\\?\C:\Music"), Some('C'));
        assert_eq!(windows_drive_letter("C:"), Some('C'));
        assert_eq!(windows_drive_letter(r"\\host\share"), None);
        assert_eq!(windows_drive_letter("/music"), None);
        assert_eq!(windows_drive_letter("1:"), None);
    }

    #[test]
    fn names_map_to_kinds() {
        assert_eq!(FsKind::from_name("vfat"), FsKind::Fat32);
        assert_eq!(FsKind::from_name("FAT32"), FsKind::Fat32);
        assert_eq!(FsKind::from_name("msdos"), FsKind::Fat32);
        assert_eq!(FsKind::from_name("exFAT"), FsKind::ExFat);
        assert_eq!(FsKind::from_name("fuse.exfat"), FsKind::ExFat);
        assert_eq!(FsKind::from_name("NTFS"), FsKind::Ntfs);
        assert_eq!(FsKind::from_name("ntfs3"), FsKind::Ntfs);
        assert_eq!(FsKind::from_name("ext4"), FsKind::Ext4);
        assert_eq!(FsKind::from_name("apfs"), FsKind::Apfs);
        assert_eq!(FsKind::from_name("hfs"), FsKind::HfsPlus);
        assert_eq!(FsKind::from_name("btrfs"), FsKind::Other);
        assert_eq!(FsKind::from_name("fuseblk"), FsKind::Other);
        assert_eq!(FsKind::from_name("fuse.fusefat"), FsKind::Fat32);
    }

    #[test]
    fn limits() {
        assert_eq!(FsKind::Fat32.max_file_size(), Some(4_294_967_295));
        assert_eq!(FsKind::ExFat.max_file_size(), None);
        assert_eq!(FsKind::Ext4.name_limit(), NameLimit::Utf8Bytes(255));
        assert_eq!(FsKind::Ntfs.name_limit(), NameLimit::Utf16Units(255));
        assert!(!FsKind::Ext4.case_insensitive());
        assert!(FsKind::Fat32.case_insensitive());
        assert_eq!(FsKind::Fat32.mtime_step_secs(), 2);
        assert_eq!(FsKind::ExFat.mtime_step_secs(), 2);
    }

    /// R-H1: on FAT and exFAT, times read through the 2-second DOS field
    /// (rounded down to an even second) still rise strictly in queue order.
    #[test]
    fn timestamps_survive_dos_two_second_rounding() {
        use crate::plan::{timestamp_base, timestamp_for};
        use std::time::{Duration, SystemTime, UNIX_EPOCH};
        let dos = |t: SystemTime| t.duration_since(UNIX_EPOCH).unwrap().as_secs() & !1;
        for kind in [FsKind::Fat32, FsKind::ExFat, FsKind::Other] {
            let step = Duration::from_secs(kind.mtime_step_secs());
            for now in [1_700_000_000, 1_700_000_001] {
                let now = UNIX_EPOCH + Duration::from_secs(now);
                let base = timestamp_base(now, 500, step);
                let rounded: Vec<u64> = (0..500)
                    .map(|i| dos(timestamp_for(base, i, step)))
                    .collect();
                assert!(
                    rounded.windows(2).all(|w| w[0] < w[1]),
                    "{kind:?}: times tie after 2-second rounding"
                );
            }
        }
    }

    #[test]
    fn detects_the_temp_folder() {
        let dir = tempfile::tempdir().unwrap();
        let info = detect(dir.path()).expect("detect");
        assert!(!info.name.is_empty());
        assert!(info.free_bytes.is_some());
    }

    #[test]
    fn mountinfo_longest_match() {
        let info = "22 1 8:1 / / rw - ext4 /dev/sda1 rw\n\
                    40 22 8:17 / /media/usb\\040stick rw - fuseblk /dev/sdb1 rw\n\
                    41 22 8:18 / /media/ex rw - fuse.exfat /dev/sdc1 rw\n";
        assert_eq!(
            best_mount(info, Path::new("/media/usb stick/Music")).as_deref(),
            Some("fuseblk")
        );
        assert_eq!(
            best_mount(info, Path::new("/media/ex/a")).as_deref(),
            Some("fuse.exfat")
        );
        assert_eq!(
            best_mount(info, Path::new("/home/x")).as_deref(),
            Some("ext4")
        );
        assert_eq!(best_mount("garbage", Path::new("/")), None);
    }
}
