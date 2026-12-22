# Closing the project dashboard

[CliDashboard](CliDashboard.tla) follows a single user request from a verified
status through a possible quit. An action can finish while the screen is open
or after the user closes it. A lost pipe or an incomplete drain cannot confirm
success. The dashboard never repeats the request on the user's behalf.

| Property | Model and implementation | Regression | Fault injected |
| --- | --- | --- | --- |
| `Authorized` | `Status` and `Replace` change the last observation and the selected checkout independently. A change can replace the directory or registration ID, or introduce a nearer project. `Launch` checks both in [Dashboard::start_action and command](../../../../packages/hack-cli/src/tui/mod.rs) and [Project::unchanged](../../../../packages/hack-cli/src/project.rs). | `a_pending_status_cannot_authorize_a_project_command`, `replacing_the_selected_directory_revokes_the_next_action`, `entry_registers_the_checkout_and_a_replaced_name_revokes_control`, `a_nearer_project_revokes_the_dashboard_path_before_an_action` | `negative` accepts a pending status. `changed-root` uses a replacement directory. |
| `Authorized` for Direct VM projects | `PinDirect` binds the [dashboard child](../../../../packages/hack-cli/src/tui/child.rs) to one [saved mapping](../../../../packages/hack-cli/src/saved/direct.rs). A new generation or replacement record invalidates the action. | [Record replacement](../../../../packages/hack-cli/src/native/direct/tests.rs) and [missing owner PTY test](../../../../packages/hack-cli/tests/dashboard.rs). | `direct-owner`, `direct-skip` |
| `Authorized` for service actions | `RequestService` stores the exact service and Compose project. `Recheck` compares both against a new read before [launch](../../../../packages/hack-cli/src/tui/mod.rs). | `selected_actions_recheck_status_pin_the_compose_project_and_never_expand_the_scope`, `a_changed_project_removed_service_or_native_backend_cannot_fall_back_to_a_project_action`, `quitting_a_pending_service_check_cancels_the_intent` | `service-skip` dispatches while checking. `service-change` runs despite a mismatch. |
| `Authorized` for a first start | An explicit never-started status with no validation errors offers only `up`. Saved, adopted and Native observations are project-wide. Only classic Compose can request a service action. | `a_never_started_project_offers_up_only_for_a_complete_typed_absence`, `authored_compose_status_keeps_logs_and_disallows_classic_service_switches` | `fresh-scope` lets an unrelated command start from the empty project. |
| `Authorized`, `RestoredFirst` for Direct VM shells | `Handoff` gives the foreground client exclusive use of the restored terminal. `AdmitShell` rechecks the selected checkout after terminal restoration and compares the observed container with the selected run, boot and service PID. `shell-selection` accepts an outdated checkout even when the guest service still matches. | `native_shell_uses_only_one_current_running_binding`, `unavailable_direct_shell_never_transfers_and_returns_the_keyboard` and the installed [Direct VM PTY](../../../../packages/hack-cli/tests/direct_project.rs) | `shell-change`, `shell-selection`, `shell-raw`, `shell-reader` |
| `Single` | `Launch` models acquiring the one action slot. The input loop and `start_action` run on the same thread. | `project_dashboard_search_and_single_action_drain` | `duplicate` accepts a second action while the first runs. |
| `RestoredFirst`, `Settled` | `Quit` ends the event loop. `Finish` represents the restoration attempt in `interact` followed by dropping transient reads in `Dashboard::finish`. `Return` requires the action to have finished. | `stalled_reads_never_prevent_quit_or_signal_teardown`, `an_action_drains_both_chatty_pipes_even_after_quit` | `raw-drain` skips restoration. `left-reader` keeps a reader. `abandon` leaves a running action. |
| `Forwarded`, `Owned` | `Forward` represents one interrupt or signal taken by the drain loop and passed to [Task::signal_owned_group](../../../../packages/hack-cli/src/process.rs). The same thread owns the group and the wait. | `a_second_signal_reaches_the_owned_action_after_the_tty_is_restored`, `a_read_group_remains_owned_until_its_last_writer_closes` | `lost-signal` drops a later TERM. `stale-group` signals after reaping. |
| `BothStreams` | `Observe` is an exit visible to `Task::exit_ready` without reaping. `Close` represents each EOF. `Task::poll` can `Reap` normally after both or `Expire` with an incomplete result after five seconds. | `a_successful_action_with_an_inherited_writer_is_incomplete`, `an_action_drains_both_chatty_pipes_even_after_quit` | `one-stream` ends a drain early. `false-success` accepts an inherited writer on timeout. |

The [PTY tests](../../../../packages/hack-cli/tests/dashboard.rs) exercise the compiled
binary. The [process tests](../../../../packages/hack-cli/src/process.rs) also use
real pipes. TLC 1.7.4 on OpenJDK 17 explored 713 distinct states at depth 13.
One worker checks each of nineteen negative controls.

## Limits

One request, one representative reader, two pipes, one child and at most two
distinct signal samples. A later deliberate command starts a new instance of
the model. The shell branch abstracts guest execution and covers the handoff
and authorization decision. The authored environment model covers private
submission. A change after the final path check, kernel signal coalescing,
delivery failure, hung actions, a failed terminal restore, crashes and tmux
handoff are outside the model. The status and checkout observations are held
at launch. The model checks the decision at that point, not the contents of an
already running checkout. Pipe errors are grouped with failed outcomes.
There is no fairness, elapsed-time or eventual-exit claim.
