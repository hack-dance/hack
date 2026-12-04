# Convert fixtures: real CLI output

Captured verbatim from `hack` built from this branch, run on Linux with the
Compose backend against scratch legacy projects (busybox services), in the
order the desktop app runs them. Regenerate the same way when the converter
changes; the app's parsers are tested against these files.

| File | Command | Project |
| --- | --- | --- |
| `import-route-refused.json` | `hack config import --dry-run --json --path <root>` | Two services, one with a Caddy route on `hack-dev` (routes, networks and labels are refused) |
| `import-complete.json` | same | Two services, `dev_host`, no route or volume |
| `import-volumes-refused.json` | same | The adoptable shape: a named volume (import refuses volumes) |
| `adopt-dry-no-instance.json` | `hack config adopt --dry-run --stop --json --path <root>` | No adoptable instance (or `dev_host` set) |
| `adopt-dry-stop-ready.json` | same | The adoptable shape, running |
| `adopt-dry-running-without-stop.json` | `hack config adopt --dry-run --json --path <root>` | The adoptable shape, running, without `--stop` |
| `convert.txt` | `hack config adopt --stop --path <root>` | Convert: exit 0 |
| `undo.txt` | `hack config adopt --rollback --path <root>` | Undo with the project stopped: exit 0 |
| `undo-while-running.txt` | same | Undo while the converted project runs: exit 1 |
| `undo-after-edit.txt` | same | Undo after the converted file was replaced: exit 1 |
