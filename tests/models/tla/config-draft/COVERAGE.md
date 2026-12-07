# Desktop config draft model coverage (HACK-2853)

`ConfigDraft.tla` checks the desktop app's edit model for one open config file
(`apps/desktop/core/src/config_edit/buffer.rs`). File contents are abstract
version numbers: `disk` is the file, `base` the version the user loaded,
`draft` the working copy Form and Source share. The chart is
`apps/desktop/diagrams/config-draft.mmd`.

| Invariant | Meaning |
| --- | --- |
| `NoBlindOverwrite` | A save replaces only Base, the version the user chose to replace with Keep mine, or a missing file after Recreate. |
| `EditsKept` | The user's latest edit stays in the draft until a save, Reload or Revert. Merge keeps it inside the merged draft. |
| `NoopWritesNothing` | A save with no edits and nothing armed never writes. |
| `QuitKeepsEdits` | Quitting or closing the window leaves a dirty draft behind only after Discard. Save all quits only when its save left the draft clean. |

| Configuration | Guard removed | Result |
| --- | --- | --- |
| `positive` | none, `MaxEdits = 2`, `MaxOutside = 2` | no error, 2702 distinct states |
| `negative` | save trusts the last check instead of re-reading the disk | `NoBlindOverwrite` at `Save` after an outside write |
| `quiet-reload-dirty` | a quiet reload also replaces a dirty draft | `EditsKept` at `Check` |
| `keep-mine-any` | Keep mine arms "any version" instead of the one shown | `NoBlindOverwrite` at `Save` over a third version |
| `noop-writes` | an unchanged draft still writes | `NoopWritesNothing` at the first `Save` |
| `quit-before-clean` | Save all quits after its save whatever the outcome | `QuitKeepsEdits` at `FinishSaveAll` after an outside write refused the save |

Every negative control runs with one TLC worker (`negativeWorkers: 1` and
`workers: 1` in `scripts/lib/tla-runtime-models.ts`); the positive check keeps the
runner's two. Each control's invariant is broken by more than one trace, and the
runner accepts one final state per control. With two workers the order of the
search depends on the host's load: in 320 runs of `negative` on a loaded build host,
63 reported another blind save first (after an outside delete 48 times, after an
edit and then an outside write 3 times, and one step later, after two outside
writes, 12 times). One worker searches breadth-first in a fixed order and reports
the save after an outside write and an edit every time (HACK-2999).

| Model action | Source |
| --- | --- |
| `Edit` | `Buffer::edit`, `Buffer::remove`, `Buffer::set_text` |
| `Check` / `Observe` | `Buffer::check_disk` / `Buffer::observe` |
| `Reload`, `KeepMine`, `Merge`, `Revert`, `Recreate` | the methods of the same names |
| `Save` | `Buffer::save_with`: re-read, compare SHA-256, temp file, fsync, rename |
| `RequestQuit`, `CancelQuit`, `DiscardQuit`, `SaveAll` | `config_edit::quit::Flow::request`, `cancel`, `discard`, `save_all` |
| `SaveAllSave`, `FinishSaveAll` | `Flow::step` (`Readiness::Ready` → Save; otherwise go only on `Clean`), driven by `app/src/config_view/quit.rs` |

Each implementation guard has a unit test in `buffer.rs`:
`a_hash_mismatch_refuses_the_save_and_keeps_both_versions` (`negative`),
`an_outside_edit_with_no_draft_reloads_quietly` and
`reload_drops_the_edits_only_after_handing_them_back_as_a_patch`
(`quiet-reload-dirty`), `keep_mine_replaces_only_the_version_the_user_saw`
(`keep-mine-any`) and `a_no_op_open_and_save_writes_nothing` (`noop-writes`).
The quit guard is tested in `config_edit/quit.rs`
(`a_save_that_leaves_edits_cancels_the_quit`) and, through a real window, in
`app/src/config_view/quit.rs` (`a_save_that_does_not_land_cancels_the_close`,
`save_all_writes_the_draft_then_closes`; these need `--features screenshots`).

**Not covered.** The model makes the compare and the rename one atomic step.
The real save re-reads and compares, then renames, so a writer that lands
between the two is overwritten. The read after the rename catches a writer that
lands after it (`a_writer_that_races_the_rename_is_caught_by_the_verify_read`),
and the replaced bytes stay available through Restore previous version, but a
write inside the window itself is not prevented; rename can't compare first.
A disk check that finds the file missing, or back at Base, clears any pending outside version and disarms Keep mine (`a_delete_after_a_conflict_or_keep_mine_can_still_be_recreated`, `keep_mine_disarms_when_the_file_returns_to_base`); a raced save keeps the saved text as a dirty draft rather than committing it as Base. Progress (that a save eventually goes through) is not checked: there is no liveness property and deadlock checking is off. A non-text outside change is not modelled; `a_non_text_outside_change_never_loads_quietly` covers it.
Merge's replay is a choice in the model; the per-path conflict rule is tested
in `buffer.rs`, not modelled. The quit path is modelled for one file; Save
all's walk over several files (stop at the first that isn't clean, check the
dirty list again before leaving) is tested in `config_edit/quit.rs`, not
modelled. macOS's Dock Quit is not covered: GPUI only reports it after the fact
(`applicationWillTerminate`), so only Cmd-Q and the window's close button ask.
Undo, redo, read-only checkouts, filesystem durability and the CLI check are not
modelled. No fairness or liveness is asserted.
