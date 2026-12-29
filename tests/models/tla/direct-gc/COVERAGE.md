# Direct image collection during a launch

`Preserve` requires a selected disk to survive collection through boot, use
and stop. The model follows one initially unowned disk, one new project,
one collector and at most one loss of the collector's parent.

| Transition | Runtime operation |
| --- | --- |
| Select | `direct_project::launch` takes a shared inventory lock before looking up builds or registry images. |
| Advance | Launch records the verified selection before releasing the lock and starting the VM. Stop leaves that selection in place. |
| Scan | `reclaim::collect` takes the exclusive lock and reads all selections. The model combines a successful scan and spawn. An incomplete scan cannot start deletion. |
| Crash, Collect | `ImageStoreCli::gc` passes the lock to the child on standard input. The child can finish even if the parent exits. |

TLC 1.7.4 explores 21 states. Without inheritance, the parent can exit
after an empty scan, a launch can select the disk, and the surviving
collector can then unlink it. The Rust collection test checks the lock
handoff, live and stopped selections, build receipts and refusal on missing
evidence. The model assumes cooperating clients and atomic receipt publication.
It omits real file descriptors, storage failures, disk sharing and retries.
