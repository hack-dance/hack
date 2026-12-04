# Convert fixtures: real CLI output

Captured verbatim from `hack` built from this branch (with `next` a64e580216 merged in, including the adoption routing converter, #1386), run on Linux with the
Compose backend against scratch legacy projects (busybox services), in the
order the desktop app runs them. Regenerate the same way when the converter
changes; the app's parsers are tested against these files.

| File | Command | Project |
| --- | --- | --- |
| `import-route-refused.json` | `hack config import --dry-run --json --path <root>` | Two services, one with a Caddy route on `hack-dev` (routes, networks and labels are refused) |
| `import-routed-refused.json` | same | The routed shape the adoption routing converter accepts (`dev_host`, `oauth`, `<host>,<host>.gy` label, `hack-dev`, a named volume): import still refuses it |
| `import-complete.json` | same | Two services, `dev_host`, no route or volume |
| `import-volumes-refused.json` | same | The adoptable shape: a named volume (import refuses volumes) |
| `adopt-dry-no-instance.json` | `hack config adopt --dry-run --stop --json --path <root>` | No adoptable instance (or `dev_host` set) |
| `adopt-dry-stop-ready.json` | same | The adoptable shape, running |
| `adopt-dry-routed-no-router.json` | `hack config adopt --dry-run --stop --json --path <root>` | The routed shape, running, with no global Hack proxy in this Hack home: refused (routing adoption binds to the running global proxy) |
| `adopt-dry-running-without-stop.json` | `hack config adopt --dry-run --json --path <root>` | The adoptable shape, running, without `--stop` |
| `convert.txt` | `hack config adopt --stop --path <root>` | Convert: exit 0 |
| `undo.txt` | `hack config adopt --rollback --path <root>` | Undo with the project stopped: exit 0 |
| `undo-while-running.txt` | same | Undo while the converted project runs: exit 1 |
| `undo-after-edit.txt` | same | Undo after the same valid edit was written in place (same inode): exit 1 |
| `up-after-in-place-edit.txt` | `hack up --detach` (its error line) | After that in-place edit: exit 1 (HACK-2905) |
| `receipt-active.json`, `receipt-rolled-back.json` | `.hack/.internal/legacy-compose-adoption-v1/receipt.json` | After Convert, and after Undo |
