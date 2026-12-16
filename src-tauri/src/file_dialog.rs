//! The file dialogs QFO opens, as one small wrapper around the dialog
//! plugin's builder, so the end-to-end tests can answer them in test
//! builds (see `e2e_hooks.rs`). In every other build it is exactly the
//! plugin's dialog.

use tauri::Runtime;
use tauri_plugin_dialog::{FileDialogBuilder, FilePath};

/// A file dialog of the operating system. In test builds with the
/// `e2e-hooks` feature (never in a release), the end-to-end tests answer
/// it instead (see `e2e_hooks.rs`); otherwise it is exactly the plugin's.
pub struct Dialog<R: Runtime> {
    inner: FileDialogBuilder<R>,
    #[cfg(feature = "e2e-hooks")]
    title: String,
}

impl<R: Runtime> Dialog<R> {
    pub fn new(inner: FileDialogBuilder<R>, title: &str) -> Self {
        #[cfg(not(feature = "e2e-hooks"))]
        let _ = title;
        Dialog {
            inner,
            #[cfg(feature = "e2e-hooks")]
            title: title.to_string(),
        }
    }

    pub fn add_filter(mut self, name: &str, extensions: &[&str]) -> Self {
        self.inner = self.inner.add_filter(name, extensions);
        self
    }

    pub fn set_file_name(mut self, name: impl Into<String>) -> Self {
        self.inner = self.inner.set_file_name(name);
        self
    }

    /// The test's answer, if the end-to-end hooks are on.
    #[cfg(feature = "e2e-hooks")]
    fn hooked(&self) -> Option<Vec<FilePath>> {
        crate::e2e_hooks::pick(&self.title).map(|v| v.into_iter().map(FilePath::Path).collect())
    }

    #[cfg(not(feature = "e2e-hooks"))]
    fn hooked(&self) -> Option<Vec<FilePath>> {
        None
    }

    pub fn blocking_pick_files(self) -> Option<Vec<FilePath>> {
        match self.hooked() {
            Some(v) => Some(v).filter(|v| !v.is_empty()),
            None => self.inner.blocking_pick_files(),
        }
    }

    pub fn blocking_pick_file(self) -> Option<FilePath> {
        match self.hooked() {
            Some(v) => v.into_iter().next(),
            None => self.inner.blocking_pick_file(),
        }
    }

    pub fn blocking_pick_folder(self) -> Option<FilePath> {
        match self.hooked() {
            Some(v) => v.into_iter().next(),
            None => self.inner.blocking_pick_folder(),
        }
    }

    pub fn blocking_save_file(self) -> Option<FilePath> {
        match self.hooked() {
            Some(v) => v.into_iter().next(),
            None => self.inner.blocking_save_file(),
        }
    }
}
