//! QFO device detection: USB sticks, external drives, SD cards and phones.
//! Milestone 1 is a scaffold; detection arrives in a later milestone.

/// The kind of storage a source or destination lives on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceKind {
    /// A folder on the computer's own drives.
    LocalFolder,
    /// A removable drive mounted as a file system (USB stick, SD card, external disk).
    RemovableDrive,
    /// A phone or player reached over MTP.
    Phone,
}

impl DeviceKind {
    /// A short, user-facing label.
    pub fn label(self) -> &'static str {
        match self {
            DeviceKind::LocalFolder => "Folder",
            DeviceKind::RemovableDrive => "Drive",
            DeviceKind::Phone => "Phone",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_are_short_and_distinct() {
        let all = [
            DeviceKind::LocalFolder,
            DeviceKind::RemovableDrive,
            DeviceKind::Phone,
        ];
        for (i, a) in all.iter().enumerate() {
            assert!(!a.label().is_empty() && a.label().len() <= 12);
            for b in &all[i + 1..] {
                assert_ne!(a.label(), b.label());
            }
        }
    }
}
