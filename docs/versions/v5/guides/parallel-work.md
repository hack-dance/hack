# Run a branch or worktree beside main

A project can have more than one running copy. Each copy is an **instance**. A
second copy for another branch is a **branch instance**: it has its own
containers, its own addresses and its own logs, and it runs beside the main one.
With a Compose file, `hack up` in a linked Git worktree uses the checked-out
branch when `worktree.auto_branch` is enabled (the default). Use `--branch`
to override it. For a native-format project on the native engine, pass
`--branch <name>` to [select a branch instance](#native-backend).

This example uses a project with a Compose file. Read
[Worktrees and watchers](../../guides/development-runtime-safety.md) before choosing
shared or per-worktree files.

```sh
git worktree add ../project-review -b review-work
cd ../project-review
hack up --detach
hack open
hack ps
```

The branch instance has its own hostnames such as
`api.review-work.<project>.hack.local`. Compose `hack ps` uses the enclosing
worktree even when the project lives in a subdirectory such as `apps/api`.

In a detached linked worktree with a Compose file and no `--branch`,
`hack ps` (Compose and native) and native
`hack status` list the base instance and every branch instance and mark which one
this checkout maps to (Compose `hack status` lists registered projects and their
branch instances), while state-changing and single-instance commands (`up`, `down`,
`restart`, `run`, `exec`, `open`) require an explicit `--branch <name>` unless you
set `worktree.auto_branch=false` to select the base instance.
`hack status --branch <name>` and `hack projects --details --branch <name>` target a
single branch instance the same way as `hack ps --branch <name>`. Stop the instance
from its owning checkout when finished.

A branch instance never shares a host with the base instance. Every host in a
service's Caddy labels under the project's names (`<project>.hack`,
`<project>.hack.local` and the OAuth alias form such as `<project>.hack.gy`) gets
the branch inserted, whichever of these forms `dev_host` uses. Any other host is
dropped from the branch instance and stays with the base instance; `hack up` on
Docker Compose warns about each one. A label with no host under the project's
names refuses the branch start and names the label. After a Docker Compose
`hack up`, Hack also warns when another running instance lists one of this
instance's hosts; the native backend refuses such a collision instead.

## What a branch instance still shares

A separate branch instance does not isolate external databases, shared
bind-mounted files or credentials. Coordinate with people and agents: name the
checkout and branch, assign service and file ownership, and keep one owner for
lifecycle operations against an instance.

## Cleanup of old terminal sessions

Stale terminal-session cleanup preserves configuration and environment inputs
that current resolution reads. When configuration cannot be verified, automatic
cleanup skips removal rather than guessing which files are unused.

## Native backend

Projects and worktrees can run together when the VM shares their required
folders. With a Compose file, `up` restarts an idle pool to add a worktree
folder you've approved. If other projects use the pool, run `down` in each
first. If the pool is starting or stopping, wait for it to finish and retry.
You can also [prepare several folders before the next boot](../native/setup.md#https-routes-and-source-sharing).

For a native-format project, `up` keeps the folders of an existing VM.
Authored native configuration uses its [explicit branch selector](https://github.com/hack-dance/hack/blob/next/docs/reference/native-authored-commands.md).
Without `--branch`, the command selects the base instance and refuses a
route that resolves to the worktree branch.

A native-format project with its one route starts a branch instance with
`hack up --branch <name>` on its own hosts: `https://<name>.<project>.<domain>`,
and `https://<name>.<project>.hack.gy` with `oauth.enabled`. The base and the
branch instance each hold their own HTTPS lease; `hack down --branch <name>`
stops only the branch instance, and `hack open --branch <name>` gives its
address. See [Native start](../native/start.md).
