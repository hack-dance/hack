# Start this project

Work from the existing checkout. Each cloud task is already isolated; make a
git worktree only when asked.

## Activate the tools in each shell

```sh
cd /workspace/<repo>
export PATH="/workspace/.<repo>-tools/hack-next/bin:$PATH"
export HACK_NO_INTERACTIVE=1
hack-next --version
```

## Secrets

The environment provides `HACK_ENV_SECRET_KEY`. Use Hack to give tokens to the
one command that needs them (`hack-next env exec` or `hack-next host exec`);
never print them or write them to a shell profile, log or file. If the Install
script stopped, fix that before type checks or tests.

## Tier 1: always available, no services

Run commands that need the project's env through Hack:

```sh
hack-next env exec --service <service> -- <test or type-check command>
hack-next env explain <KEY> --service <service>
```

## Tier 2: the full stack, only when the preflight passes

```sh
docker info >/dev/null 2>&1 && docker compose version >/dev/null 2>&1
```

Also run the project's own read-only cloud-credential checks, if it has any.
If any check fails, report what is missing and carry on with tier 1. Do not
start an interactive sign-in. If they pass:

```sh
hack-next global up --no-interactive
hack-next up --detach --no-interactive --json
hack-next ps
for i in $(seq 1 60); do hack-next exec <service> -- <one-line health check> && break; sleep 1; done
```

On failure read `hack-next logs <service> --compose --no-follow --tail 200`.
Run `hack-next down` only if this task started the stack.
