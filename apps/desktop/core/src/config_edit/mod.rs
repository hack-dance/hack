//! The desktop Config edit model: the project's Hack config file on disk is
//! the source of truth.
//!
//! The app reads the file, keeps the user's edits as a draft and writes the
//! draft back atomically. Form edits patch byte ranges of the draft text and
//! never re-serialize the file, so key order, indentation and blank lines
//! survive, and a one-field edit is a one-line `git diff`. Before every save
//! the file is re-read and compared by SHA-256 with what the user loaded; a
//! change made outside Hack is never overwritten without the user choosing
//! Reload, Keep mine or Merge. The CLI is used only to check a file
//! (`hack config validate`), never to write one.
//!
//! - [`json`]: strict JSON with byte ranges.
//! - [`patch`]: form edits as text patches.
//! - [`buffer`]: Disk, Base and Draft for one open file, its save and its
//!   outside-change handling.
//! - [`validate`]: syntax, local checks and the CLI check.
//! - [`diff`]: line counts and the patch a Reload copies.
//! - [`quit`]: quitting or closing the window with unsaved drafts.

pub mod buffer;
pub mod clock;
pub mod convert;
pub mod diff;
pub mod disk;
pub mod json;
pub mod lifecycle;
pub mod patch;
pub mod quit;
pub mod sections;
pub mod services;
pub mod settings;
pub mod validate;

pub use buffer::{Buffer, DiskCheck, Format, MergeBlock, OpenError, Phase, SaveError, Saved};
pub use json::{JsonPath, Segment};
pub use patch::{Op, PatchError};
pub use sections::Section;
