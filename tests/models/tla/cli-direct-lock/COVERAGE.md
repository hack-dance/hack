# Settling the lock of a killed command

[CliDirectLock](CliDirectLock.tla) follows the operation lock of one project that
uses `hack.config.json`. Three frontends compete. Each is the
[Rust CLI](../../../../packages/hack-cli/src/saved/claim.rs), or an older frontend that
leaves an empty directory. `SIGKILL` can land between any two steps. A runtime request,
the VMM command that it starts and a lifecycle command can all outlive the command that
started them.

TLC reaches 471,286 states. The `generations` instance has four current frontends and
431,233 states and no lifecycle or VMM commands. In it, one can settle a lock and another can take it again, be killed
and be settled, while a third still acts on what it read earlier. Each of the ten
negative controls must fail its own invariant with the selected trace fields.

| Control | Invariant | Fault |
| --- | --- | --- |
| `negative` | `UnprovenStays` | Take over a marked lock without the kernel lock. |
| `unshared` | `NothingStolen` | Start a runtime request that does not share the kernel lock. |
| `shallow` | `NothingStolen` | Do not pass the kernel lock on to the VMM command. |
| `covered` | `NothingStolen` | Keep the mark while a lifecycle command runs. |
| `ownerless` | `UnprovenStays` | Take over a directory that has no mark. |
| `late` | `UnprovenStays` | Publish a marked directory before taking its kernel lock. |
| `bare` | `NeverStranded` | Publish the directory before marking it. |
| `swapped` | `OneHeir` | Skip the check that the name still leads to the locked directory. |
| `generation` | `LaterStays` | The same fault, after the lock was settled and taken again. |
| `leak` | `CanSettle` | Let the VM inherit the kernel lock from the VMM command. |

`NeverStranded` covers a kill at any step of a covered command. The implementation keeps
the mark in an extended attribute of the empty lock directory. It prepares that directory
under a private name, gives it the lock's name with one exclusive rename and ends both with
one `rmdir`. An empty private directory that a kill leaves behind is not modelled.

The model gives each generation its own identity. The implementation uses the device, inode
and creation time. As with every release here, the last identity check and `rmdir` are two
steps. `rmdir` can therefore remove an empty directory that something other than Hack put in
place between them, but never one with contents.

`NoOverlap` and `NothingStolen` also cover older frontends. `CanSettle` applies only to
a marked lock. A lock without a mark stays, whatever happened to its owner.

The short lock that protects one update of the saved run uses the same claim. It is
taken only under the operation lock, so the model does not repeat it. If it alone was left
behind, settling takes a new operation lock first. Journals, the
saved run and the boot identity in the mark are not modelled.
[Tests](../../../../packages/hack-cli/src/saved/direct.rs) cover them. The kernel is
assumed to drop a lock with the last descriptor that shares it.

The model kills a runtime request before its VMM command only once the frontend is dead.
If the frontend still lives, it owns the cleanup, which this change does not alter.
`CanSettle` shows that no process holds a covered lock any more. It does not show that
the following file operations succeed.
