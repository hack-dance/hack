//! Recovery diagnostics shared with existing snapshot manifests.
pub(super) const CONFLICT: &str = "The file changed since the upgrade step wrote it; left unchanged. Check it, then rerun with overwrite to keep the current file in the snapshot and restore the snapshot's copy.";
pub(super) const NO_AFTER: &str = "The upgrade step did not record what it wrote here, so a change cannot be told apart from the step's own write; left unchanged. Rerun with overwrite to restore the snapshot's copy (the current file is kept in the snapshot).";
pub(super) const NOT_A_FILE: &str = "A link, directory or other entry is at this path; left unchanged. Move it aside, then rerun the restore.";
pub(super) const DAMAGED: &str = "The snapshot's copy of this file is missing or does not match its recorded digest; nothing was restored here.";
pub(super) const ERROR: &str = "The file could not be restored at this path; left as it was.";
pub(super) const GIT_ENVIRONMENT: &str = "GIT_DIR or GIT_WORK_TREE is set, so the snapshot directory may be part of a Git working tree; nothing was changed here. Unset them and rerun the restore.";
pub(super) const NO_WORK_DIR: &str =
    "The snapshot's private working directories could not be prepared; nothing was changed here.";
pub(super) const CROSS_FILESYSTEM: &str = "This file is on another filesystem than the snapshot, so it cannot be restored without leaving temporary copies of its contents beside it (where Git could pick them up); nothing was changed here. Put the file back by hand, or rerun with a snapshot on the same filesystem.";
pub(super) const NO_HARD_LINKS: &str = "This directory's filesystem does not support hard links, so the snapshot's copy cannot be put back without risking a file that appears meanwhile; nothing was changed here.";
pub(super) const PUT_BACK_UNRESTORED: &str = "The snapshot's copy could not be put back at this path, so the file that was there was put back; nothing was restored here.";
pub(super) const NOT_PUBLISHED: &str = "The snapshot's copy could not be put back at this path; the file that was there is kept at keptAs.";
pub(super) const REOCCUPIED: &str = "Another file appeared at this path during the restore; it was left as it is, so the path does not hold the snapshot's state (absent).";
pub(super) const NON_FILE_ASIDE: &str = "A link, directory or other entry was found at this path during the restore and is kept at keptAs; nothing was restored here. Move it back by hand if it belongs there.";
pub(super) const STRANDED_AT: &str = "The current file could not be kept in the snapshot, and another file appeared at this path meanwhile; the current file is at keptAs. Nothing was deleted.";
pub(super) const INTERRUPTED_ASIDE: &str = "An earlier restore was interrupted after it moved the file at this path into the snapshot (kept at keptAs), and that file is not what the upgrade step recorded; the path was left empty. Check the kept file, then move it back by hand or rerun with overwrite to restore the snapshot's copy.";
