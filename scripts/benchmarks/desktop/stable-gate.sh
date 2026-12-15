#!/usr/bin/env bash
# Stable perf gate: a GPUI stable candidate against the previous published stable, the full launch, session and
# windows phases of native-bench over interleaved rounds, all under the perflab lock (about 40 minutes on mini).
#
#   scripts/benchmarks/desktop/stable-gate.sh <candidate: Ardia.app, .dmg or .zip> [options]
#     --previous <version>       the control stable (default: the newest published stable below the candidate)
#     --control <app>            use this app (.app, .dmg or .zip) as the control instead of downloading one
#     --control-bundle <file>    the bench bundle for a React Native control (0.2.50 and older): built from its own
#                                tag, as scripts/benchmarks/perf/README.md › Gating a release says; a GPUI control
#                                takes none
#     --rounds <n>               interleaved rounds, 2 to 9 (default 2: one round can only fail on separated ranges)
#     --out <dir>                work folder (default: $HOME/ardia-scratch/sg-<candidate version>); its deepest
#                                control socket path must fit macOS's 103-byte Unix socket limit
#     --port <n>                 DevTools port for the instances (default 9388)
#
# Each round is `native-bench --prepared --only launch,session,windows --launch-runs 6 --runs 2`; gate-verdict.mjs
# reads them pooled and judges every GATE_ROWS row (launch, new tab, tab switch, new window, idle CPU and wakeups at
# 1 and 20 tabs). A nightly is never a control and never a candidate here: nightlies take quick-gate.sh.
# Both copies are signed ad hoc (scratch launches use the mock keychain), so it runs over ssh with a locked keychain.
# INT, TERM or HUP (scripts/agent/locked passes them to this script alone) stops the running bench's whole process group,
# waits for it, stops the app instances under --out (bench-sweep.mjs) and exits 130, 143 or 129, so the perflab lock is
# never given back while a bench still runs.
# Exit: 0 pass, 1 a row fails, 2 a round is invalid, 10 no candidate or control, 12 prepare, 13, 14 and 16 to 22
# the rounds, 15 no verdict or it couldn't be saved, 64 usage, a nightly on either side, a React Native control without
# --control-bundle or an --out too deep for the control socket, 75 the perflab lock stayed busy (GATE_LOCK_WAIT
# seconds, default 3600).
set -uo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
root="$(git -C "$here" rev-parse --show-toplevel)"
usage() { sed -n '2,/^set /p' "$0" | sed '$d; s/^# \{0,1\}//'; exit "${1:-64}"; }
die() { echo "stable-gate: $*" >&2; exit "${code:-10}"; }
args=("$@")
candidate="" previous="" control="" control_bundle="" out="" port=9388 rounds=2
while [ $# -gt 0 ]; do
  case "$1" in
    -h | --help) usage 0 ;;
    --previous) previous="${2:?}"; shift 2 ;;
    --control) control="${2:?}"; shift 2 ;;
    --control-bundle) control_bundle="${2:?}"; shift 2 ;;
    --rounds) rounds="${2:?}"; shift 2 ;;
    --out) out="${2:?}"; shift 2 ;;
    --port) port="${2:?}"; shift 2 ;;
    -*) usage ;;
    *) [ -z "$candidate" ] || usage; candidate="$1"; shift ;;
  esac
done
[ -n "$candidate" ] || usage
case "$rounds" in [2-9]) ;; *) code=64 die "--rounds is 2 to 9, got '$rounds'" ;; esac
case "$port" in '' | *[!0-9]*) code=64 die "--port takes a port number, got '$port'" ;; esac
[ -z "$previous" ] || [[ "$previous" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || code=64 die "--previous is a stable version (<major>.<minor>.<patch>), got '$previous': a nightly is never a control"
[ -z "$previous" ] || [ -z "$control" ] || code=64 die "--previous and --control both name the control: pass one"
if [ -z "${STABLE_GATE_LOCKED:-}" ]; then
  exec "$root/scripts/agent/locked" perflab --wait "${GATE_LOCK_WAIT:-3600}" -- env STABLE_GATE_LOCKED=1 "$0" "${args[@]}"
fi
trap '"$root/scripts/agent/unregister-builds" >/dev/null 2>&1 || true' EXIT
info() {
  local value
  value="$(/usr/libexec/PlistBuddy -c "Print :$2" "$1/Contents/Info.plist" 2>/dev/null)" && printf '%s\n' "$value"
}
is_gpui() { [ "$(info "$1" ArdiaMacApp || true)" = gpui ]; }
unpack() {
  local from="$1" into="$2"
  rm -rf "$into" && mkdir -p "$into"
  case "$from" in
    *.app) ditto --noextattr --noqtn "$from" "$into/Ardia.app" ;;
    *.zip) ditto -x -k "$from" "$into" ;;
    *.dmg)
      local mount
      mount="$(mktemp -d /tmp/stable-gate-mount.XXXXXX)"
      hdiutil attach -nobrowse -readonly -mountpoint "$mount" "$from" >/dev/null || die "couldn't mount $from"
      ditto --noextattr --noqtn "$mount/Ardia.app" "$into/Ardia.app"
      hdiutil detach "$mount" >/dev/null 2>&1 || true
      rmdir "$mount" 2>/dev/null || true ;;
    *) die "an app to gate is an .app, .dmg or .zip: $from" ;;
  esac
  local apps
  shopt -s nullglob
  apps=("$into"/*.app)
  shopt -u nullglob
  local app="${apps[0]:-}"
  [ -d "$app" ] || die "$from holds no app"
  xattr -cr "$app"
  echo "$app"
}
version=""
[[ "$candidate" == *.app ]] && [ -d "$candidate" ] && version="$(info "$candidate" CFBundleShortVersionString || true)"
work_name="${version:-$(basename "$candidate" | sed -E 's/\.(app|dmg|zip)$//; s/^[Aa][Rr][Dd][Ii][Aa]-//')}"
out="${out:-$HOME/ardia-scratch/sg-$work_name}"
mkdir -p "$out" || code=64 die "couldn't create --out $out"
out="$(cd -P "$out" && printf '%s/' "$PWD")" || code=64 die "couldn't resolve --out"
out="${out%/}"
deepest_socket="$out/round$rounds/candidate/data/session-9/ArdiaControl.sock"
[ "$(printf %s "$deepest_socket" | LC_ALL=C wc -c)" -le 103 ] ||
  code=64 die "--out $out is too deep: $deepest_socket would pass macOS's 103-byte Unix socket path limit, so the bench could never reach the app; pass a shorter --out"
cand_app="$(unpack "$candidate" "$out/candidate")" || exit 10
version="$(info "$cand_app" CFBundleShortVersionString)"
is_gpui "$cand_app" || die "the candidate $version isn't the GPUI app (ArdiaMacApp): the stable gate times the GPUI app"
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || code=64 die "the candidate is $version, not a stable: a nightly takes quick-gate.sh against the previous nightly"
if [ -n "$control" ]; then
  ctrl_app="$(unpack "$control" "$out/control")" || exit 10
else
  if [ -z "$previous" ]; then
    previous="$(node "$here/stable-gate-previous.mjs" "$version")" || die "couldn't list the published stables (above)"
    [ -n "$previous" ] || die "no published stable below $version to compare with"
  fi
  dmg="$out/Ardia-$previous.dmg"
  [ -s "$dmg" ] || curl -fsSL -o "$dmg" "https://github.com/ardia-browser/ardia/releases/download/v$previous/Ardia-$previous.dmg" ||
    die "couldn't download v$previous's DMG"
  ctrl_app="$(unpack "$dmg" "$out/control")" || exit 10
fi
control_version="$(info "$ctrl_app" CFBundleShortVersionString)"
[[ "$control_version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || code=64 die "the control is $control_version, not a stable: a nightly is never a stable's control"
bundle_args=()
if is_gpui "$ctrl_app"; then
  [ -z "$control_bundle" ] || code=64 die "the control $control_version is the GPUI app, which runs no bench bundle: drop --control-bundle"
  control_kind=gpui
else
  [ -n "$control_bundle" ] || code=64 die "the control $control_version is the React Native app: pass its own bench bundle with --control-bundle (scripts/benchmarks/perf/README.md › Gating a release)"
  [ -s "$control_bundle" ] || die "no bench bundle at $control_bundle"
  bundle_args=(--control-bundle "$control_bundle")
  control_kind=react-native
fi
echo "stable-gate: $version (candidate, gpui) against $control_version (control, $control_kind) in $out, $rounds rounds"
bench=(node "$here/native-bench.mjs" --port "$port" --template-cache "$out/templates")
labels=(--label candidate --control-label control)
child=""
# shellcheck disable=SC2329
stop_on() {
  local signal="$1" exit_code="$2"
  trap '' INT TERM HUP
  if [ -n "$child" ]; then
    kill -"$signal" -- -"$child" 2>/dev/null || kill -"$signal" "$child" 2>/dev/null || true
    for _ in $(seq 1 150); do
      kill -0 "$child" 2>/dev/null || break
      sleep 0.2
    done
    kill -KILL -- -"$child" 2>/dev/null || true
    wait "$child" 2>/dev/null || true
  fi
  node "$here/bench-sweep.mjs" stop --under "$out" >&2 || echo "stable-gate: app instances under $out are still running (above)" >&2
  echo "stable-gate: stopped by SIG$signal; the bench and its app instances are gone" >&2
  exit "$exit_code"
}
trap 'stop_on INT 130' INT
trap 'stop_on TERM 143' TERM
trap 'stop_on HUP 129' HUP
in_own_group() {
  local log="$1" rc=0
  shift
  python3 -I -c 'import os, sys; os.setsid(); os.execvp(sys.argv[1], sys.argv[1:])' "$@" > "$log" 2>&1 &
  child=$!
  wait "$child" || rc=$?
  child=""
  return "$rc"
}
code=12
in_own_group "$out/prep.log" "${bench[@]}" --adhoc --only prepare --app "$cand_app" --control "$ctrl_app" ${bundle_args[@]+"${bundle_args[@]}"} "${labels[@]}" --out "$out/prep" ||
  die "the prepare failed ($out/prep.log)"
round_dirs=()
for r in $(seq 1 "$rounds"); do
  dir="$out/round$r"
  rm -rf "$dir"
  if ! in_own_group "$dir.log" caffeinate -d -i "${bench[@]}" --prepared --app "$out/prep/candidate/app/Ardia.app" \
    --control "$out/prep/control/app/Ardia.app" --only launch,session,windows --launch-runs 6 --runs 2 "${labels[@]}" --out "$dir"; then
    round_code=$((12 + r))
    [ "$r" -lt 3 ] || round_code=$((13 + r))
    code="$round_code" die "round $r failed ($dir.log)"
  fi
  echo "stable-gate: round $r done"
  round_dirs+=("$dir")
done
verdict="$(node "$here/gate-verdict.mjs" --control control --candidate candidate --launch-runs 6 --runs 2 --json "$out/verdict.json" "${round_dirs[@]}")"
status=$?
printf '%s\n' "$verdict"
grep -q '^gate: ' <<<"$verdict" || code=15 die "gate-verdict.mjs printed no verdict (exit $status)"
rm -f "$out/verdict.md"
printf '%s\n' "$verdict" > "$out/verdict.md" || code=15 die "couldn't save the verdict to $out/verdict.md"
exit "$status"
