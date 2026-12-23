#!/usr/bin/env bash
# Run the UI tests that need a display, on private headless GNOME compositors.
# Nothing touches the live instance or the desktop.
#
# Usage: scripts/test-native-ui.sh [NAME...]
#   NAME  run only the tests whose name contains one of these (default: all)
#
# The tests take turns on a display, so they are spread over a few compositors,
# each with its own session bus. AGTK_TEST_SHARDS sets how many (default: 4).
set -euo pipefail

repo=$(cd "$(dirname "$0")/.." && pwd)
cd "$repo"

# One shard: a private bus and compositor, and the tests in a file.
if [[ ${1:-} == --shard ]]; then
  binary=$2 list=$3
  # Tests that send real input only run on a display with this name.
  display="agtk-scroll-test-$$"
  export AGTK_TEST_DISPLAY="${XDG_RUNTIME_DIR:?XDG_RUNTIME_DIR is required}/$display"
  export AGTK_TEST_BUS="${DBUS_SESSION_BUS_ADDRESS:?private session bus is required}"
  export GDK_BACKEND=wayland GSK_RENDERER=cairo GTK_A11Y=none GIO_USE_VFS=local GTK_USE_PORTAL=0
  # Room for the widest window a test opens, with both sidebars.
  mutter --headless --wayland --no-x11 --virtual-monitor 1400x900 \
    --wayland-display "$display" >"$list.mutter" 2>&1 &
  compositor=$!
  trap 'kill "$compositor" 2>/dev/null || true; wait "$compositor" 2>/dev/null || true' EXIT
  for _ in {1..50}; do
    [[ -S "$AGTK_TEST_DISPLAY" ]] && break
    kill -0 "$compositor" 2>/dev/null || break
    sleep 0.1
  done
  [[ -S "$AGTK_TEST_DISPLAY" ]] || { cat "$list.mutter" >&2; exit 1; }
  # Real input goes through this service, which comes up a moment after the display.
  gdbus wait --session --timeout 10 org.gnome.Mutter.RemoteDesktop
  mapfile -t tests <"$list"
  "$binary" --ignored --exact --test-threads=1 "${tests[@]}" >"$list.log"
  exit
fi

case ${1:-} in -h|--help) sed -n 2,9p "$repo/scripts/test-native-ui.sh"; exit 0 ;; esac
for tool in mutter dbus-run-session gdbus jq; do
  command -v "$tool" >/dev/null || { echo "test-native-ui needs $tool" >&2; exit 1; }
done

work=$(mktemp -d "${TMPDIR:-/tmp}/agtk-native-ui.XXXXXX")
trap 'rm -rf "$work"' EXIT
binary=$(cargo test --locked --test native_ui --no-run --message-format=json |
  jq -r 'select(.reason == "compiler-artifact" and .target.name == "native_ui") | .executable')
filters=("$@")
"$binary" --ignored --list "${filters[@]}" | sed -n 's/: test$//p' >"$work/all"
count=$(wc -l <"$work/all")
((count)) || { echo "no UI test matches: $*" >&2; exit 1; }
shards=${AGTK_TEST_SHARDS:-4}
((shards > count)) && shards=$count
split -n "r/$shards" -d "$work/all" "$work/shard-"

pids=()
for list in "$work"/shard-??; do
  dbus-run-session -- bash "$repo/scripts/test-native-ui.sh" --shard "$binary" "$list" >"$list.err" 2>&1 &
  pids+=("$!")
done
failed=0
for pid in "${pids[@]}"; do wait "$pid" || failed=1; done
grep -hsE '^test .* \.\.\. ' "$work"/*.log | sort || true
if ((failed)); then
  for list in "$work"/shard-??; do
    if grep -qs '^test result' "$list.log"; then
      sed -n '/^failures:$/,/^failures:$/p' "$list.log"
    else
      echo "a shard stopped before its tests were done:"
      tail -n 20 "$list.err"
    fi
  done
  exit 1
fi
echo "$count UI tests passed"
