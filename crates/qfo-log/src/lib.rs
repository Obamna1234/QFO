//! QFO's activity log: held in memory, size-limited, and scrubbed of
//! personal data before it is shown, copied or saved.
//!
//! - [`Entry`]: what happened, with QFO's own text as `&'static str` and
//!   everything else as typed [`Field`]s (paths, file names, tags, device
//!   names, serials, user names, free text).
//! - [`Log`]: a ring buffer capped by entries and bytes; debug entries are
//!   only kept while debug logging is on. It never writes to disk.
//! - [`scrub`]: turns entries into text with placeholders (`<HOME>`,
//!   `<file-1>.mp3`, `<tag-1>`, `<device-serial>`...).
//! - [`core_events`]: entries for `qfo-core` events.
//! - [`install_panic_hook`]: crashes become log entries.

pub mod core_events;
mod entry;
mod find;
mod log;
mod panic;
pub mod redact;
pub mod scrub;
pub mod time;
mod vocab;

pub use entry::{valid_code, Entry, Field, Fix, Part, Severity};
pub use log::{
    CopyRefused, Counts, Export, ExportOptions, Log, LogLine, LogView, Preview, MAX_BYTES,
    MAX_ENTRIES, MAX_EXPORT_BYTES, MIN_COPY_INTERVAL,
};
pub use panic::{crash_entry, install_panic_hook, CRASH_CODE};
pub use scrub::{format_bytes, ScrubContext, ScrubState, Scrubbed, Scrubber, MAX_LEARNT_BYTES};
