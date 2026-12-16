//! QFO core: the ordered file list and the logic that keeps that order on the
//! destination.
//!
//! Milestone 2 covers plain drives and folders (internal disks, USB sticks,
//! external drives, SD cards):
//!
//! - [`scan`]: find audio files in chosen files and folders, safely;
//! - [`srcfile`]: open source files without following swapped-in links;
//! - [`tags`]: read music tags with strict size limits;
//! - [`queue`]: the ordered list with stable ids, undo/redo and a versioned file;
//! - [`sort`]: one-click auto-sort (artist, album, disc, track);
//! - [`plan`]: destination names, order method and preflight checks;
//! - [`transfer`]: verified, resumable, one-at-a-time copying;
//! - [`verify`]: read the destination back and check contents and order.
//!
//! The core never logs: it emits structured [`events::Event`]s to an
//! [`events::EventSink`], so the activity log can subscribe later.
//! It has no networking and never runs other programs.

pub mod audio;
pub mod destfs;
pub mod error;
pub mod events;
pub mod fsinfo;
pub mod journal;
pub mod manifest;
pub mod naming;
pub mod phonepath;
pub mod plan;
pub mod queue;
pub mod scan;
pub mod sort;
pub mod srcfile;
pub mod tags;
pub mod transfer;
pub mod verify;

pub use error::{Detail, ErrorCode, Msg, QfoError};
pub use naming::{numbered_prefix, sanitize_name};
pub use plan::OrderMethod;
