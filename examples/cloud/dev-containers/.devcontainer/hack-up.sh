#!/bin/sh
# postStartCommand: runs on every container start.
set -eu
hack="$HOME/.hack-next/bin/hack-next"
for i in $(seq 1 30); do docker info >/dev/null 2>&1 && break; sleep 1; done
"$hack" config set --global proxy.bind_address 127.0.0.1
"$hack" global install --no-interactive
"$hack" up --detach --no-interactive --json
# Health check: the project's address answers through Hack's proxy on loopback.
host=$("$hack" open --json 2>/dev/null | sed -n 's|^ *"url": "https://\([^/"]*\).*|\1|p')
for i in $(seq 1 30); do
  code=$(curl --silent --insecure --noproxy '*' --resolve "$host:443:127.0.0.1" \
    --connect-timeout 5 --max-time 10 \
    --output /dev/null --write-out '%{http_code}' "https://$host/" || true)
  case "$code" in 000|502|503|504) sleep 1 ;; *) break ;; esac
done
case "$code" in 000|502|503|504) echo "hack: https://$host did not answer (HTTP $code)" >&2; exit 1 ;; esac
echo "hack: https://$host answers (HTTP $code)"
