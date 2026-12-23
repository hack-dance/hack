# Detached command on a Direct VM

[CliDirectBackground](CliDirectBackground.tla) follows one accepted legacy
`exec` or `run` and one retry with the same request key. The
[supervisor](../../../../packages/hack-cli/src/background/supervisor.rs)
can observe cancellation before launching the child or while the guest
is active. The [child](../../../../packages/hack-cli/src/background/direct.rs)
reads a fixed-length identifier and EOF. The
[dispatcher](../../../../packages/hack-cli/src/native/direct.rs)
checks the saved run again before sending a command. A retry can only
observe the original journal. No replacement run may receive the command.

The model distinguishes a known guest exit from an unconfirmed end.
The latter holds the admission slot until its existing deadline, even
when the child exits successfully. A host-side failure without a guest
exit is modeled as unknown. It can still have a failed host status in
`commands read`. A cancellation observed before spawn releases the slot.

The [writer](../../../../packages/hack-cli/src/saved/write.rs) publishes
the request key with an exclusive rename. Before publication, another
submission waits for the store lock. After publication, a retry must read
the claim immediately. The reader rejects a second hard link to the file.
The model follows one claim. The supervisor uses the same operation to
publish owner and child records for concurrent readers.

TLC reaches 276 states. Each control must fail the specified invariant.

| Control | Invariant | Fault |
| --- | --- | --- |
| negative | OriginalRun | Accept a replacement receipt. |
| frame | PrivateInput | Submit after a short identifier or trailing input. |
| retry | NoReplay | Submit twice for the same request key. |
| link | VisibleClaim | Expose the final name before unlinking the staging name. |
| trust | RejectAlias | Accept a claim with an unrelated second name. |
| omit | CanRun | Suppress a valid command. |
| guess | SuccessNeedsAck | Treat a zero exit as proof without guest confirmation. |
| forget | RetainUncertain | Release after a lost confirmation. |
| cancel | RetainUncertain | Release after stopping the host client. |
| keep | ReleaseKnown | Hold the slot after a confirmed exit. |

The [installed test](../../../../packages/hack-cli/tests/direct_project/background.rs)
covers guest input, managed values, both exit cases, timeout and reuse.
The model assumes the journal lock, private socket and saved run identity
work as specified. It does not simulate process groups, time passing, output
redaction or guest termination.
