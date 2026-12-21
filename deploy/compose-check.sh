#!/usr/bin/env bash
# Render every compose combination with placeholder env (SKADI-T-0485).
#
# Nothing validated the compose files before this: a broken overlay key or a
# typo'd interpolation surfaced at deploy time, on the machine being deployed to.
#
# Renders base, base+lab, base without the Tailscale WireGuard port, and
# base and base+lab with the secrets overlay. Runs from a scratch copy of `deploy/`
# because it writes a placeholder `.env`, and on a machine running the stack the
# real `deploy/.env` holds live credentials that must not be clobbered.
#
# `docker compose config` only *warns* about an undefined variable, so a zero
# exit is not on its own proof the file is sound — the warnings are treated as
# failures here, which is the whole point of the check.
set -euo pipefail

repo_deploy="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

cp "$repo_deploy"/docker-compose*.yml "$work/"
cp "$repo_deploy"/.env.example "$repo_deploy"/.env.lab "$work/"

fail=0

render() {
  local name="$1" envs="$2"
  shift 2
  # Later definitions win, which is how the overlays' env files are meant to
  # stack.
  local paths=""
  for e in $envs; do paths="$paths $work/$e"; done
  # shellcheck disable=SC2086
  cat $paths > "$work/.env"

  local out
  if ! out="$(cd "$work" && docker compose "$@" config 2>&1 >/dev/null)"; then
    echo "FAIL  $name — compose config exited non-zero"
    echo "$out" | sed 's/^/      /'
    fail=1
    return
  fi
  if [ -n "$out" ]; then
    echo "FAIL  $name — compose warned (undefined variable or deprecated key)"
    echo "$out" | sed 's/^/      /'
    fail=1
    return
  fi
  echo "ok    $name"
}

render "base"      ".env.example"                     -f docker-compose.yml
# With a download buffer (SKADI-T-0785): a placeholder host folder.
printf 'SKADI_BUFFER_SOURCE=/srv/skadi-buffer\n' > "$work/.env.buffer"
render "base+buffer" ".env.example .env.buffer"       -f docker-compose.yml
render "base+lab"  ".env.example .env.lab"            -f docker-compose.yml -f docker-compose.lab.yml
# Secrets-from-files overlay (SKADI-T-0702). `config` does not need the secret
# files to exist, so no placeholders are written.
# The Tailscale WireGuard port turned off (SKADI-T-0810).
render "base+no-wg-port" ".env.example"               -f docker-compose.yml -f docker-compose.no-wg-port.yml
render "base+secrets"     ".env.example"              -f docker-compose.yml -f docker-compose.secrets.yml
render "base+secrets+lab" ".env.example .env.lab"     -f docker-compose.yml -f docker-compose.secrets.yml -f docker-compose.lab.yml

# The buffer setting follows the source: empty without one, /buffer with one;
# the worker (SKADI-T-0785) and the daemon, for the audiobook join
# (SKADI-T-0797), get the mount either way.
service_config() {
  # shellcheck disable=SC2086
  cat $2 > "$work/.env"
  (cd "$work" && docker compose -f docker-compose.yml config "$1" 2>/dev/null)
}
for svc in skadi-downloader-worker skadi; do
  off="$(service_config "$svc" "$work/.env.example")"
  on="$(service_config "$svc" "$work/.env.example $work/.env.buffer")"
  if echo "$off" | grep -Eq 'SKADI_WORKER_BUFFER_DIR: ("")?$' && echo "$off" | grep -q 'target: /buffer'; then
    echo "ok    $svc buffer off: SKADI_WORKER_BUFFER_DIR empty, /buffer mounted unused"
  else
    echo "FAIL  $svc buffer off: expected an empty SKADI_WORKER_BUFFER_DIR"; fail=1
  fi
  if echo "$on" | grep -q 'SKADI_WORKER_BUFFER_DIR: /buffer$' && echo "$on" | grep -q 'source: /srv/skadi-buffer'; then
    echo "ok    $svc buffer on: SKADI_WORKER_BUFFER_DIR=/buffer from /srv/skadi-buffer"
  else
    echo "FAIL  $svc buffer on: expected SKADI_WORKER_BUFFER_DIR=/buffer and source /srv/skadi-buffer"; fail=1
  fi
done

# The Tailscale WireGuard port (SKADI-T-0810): published on the daemon and
# given to tailscaled by default, moved by TAILSCALE_WG_PORT, gone with the
# no-wg-port overlay and in the lab. The UDP port is the only one it adds.
compose_out() {
  local envs="$1"
  shift
  # shellcheck disable=SC2086
  cat $envs > "$work/.env"
  (cd "$work" && docker compose --profile tailscale "$@" 2>/dev/null)
}
udp_ports() {
  # The published UDP ports of the skadi service, one per line.
  compose_out "$1" "${@:2}" config --format json skadi \
    | /usr/bin/env python3 -c 'import json,sys; c=json.load(sys.stdin); print("\n".join(str(p.get("published")) for p in c["services"]["skadi"].get("ports",[]) if p.get("protocol")=="udp"))'
}
ts_args() {
  compose_out "$1" "${@:2}" config --format json tailscale \
    | /usr/bin/env python3 -c 'import json,sys; c=json.load(sys.stdin); print(c["services"]["tailscale"]["environment"].get("TS_TAILSCALED_EXTRA_ARGS") or "")'
}
expect() {
  if [ "$2" = "$3" ]; then echo "ok    $1"; else echo "FAIL  $1: expected '$3', got '$2'"; fail=1; fi
}
printf 'TAILSCALE_WG_PORT=41643\n' > "$work/.env.wgport"
expect "wg port default: 41642/udp published" "$(udp_ports "$work/.env.example" -f docker-compose.yml)" "41642"
expect "wg port default: tailscaled --port=41642" "$(ts_args "$work/.env.example" -f docker-compose.yml)" "--port=41642"
expect "wg port set: 41643/udp published" "$(udp_ports "$work/.env.example $work/.env.wgport" -f docker-compose.yml)" "41643"
expect "wg port set: tailscaled --port=41643" "$(ts_args "$work/.env.example $work/.env.wgport" -f docker-compose.yml)" "--port=41643"
expect "wg port off: no UDP port" "$(udp_ports "$work/.env.example" -f docker-compose.yml -f docker-compose.no-wg-port.yml)" ""
expect "wg port off: tailscaled picks its port" "$(ts_args "$work/.env.example" -f docker-compose.yml -f docker-compose.no-wg-port.yml)" ""
expect "lab: no UDP port" "$(udp_ports "$work/.env.example $work/.env.lab" -f docker-compose.yml -f docker-compose.lab.yml)" ""
# The overlays restate the daemon's HTTP port line; it must not drift from the base.
http_line='- "${SKADI_BIND:-0.0.0.0}:${SKADI_PORT:-8080}:8080"'
for f in docker-compose.yml docker-compose.no-wg-port.yml docker-compose.lab.yml; do
  if grep -qF -- "$http_line" "$work/$f"; then
    echo "ok    $f: HTTP port line matches"
  else
    echo "FAIL  $f: HTTP port line differs from $http_line"; fail=1
  fi
done

exit "$fail"
