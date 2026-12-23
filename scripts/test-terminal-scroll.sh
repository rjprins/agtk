#!/usr/bin/env bash
# Exercise VTE scrolling, terminal link clicks, brief row clicks, queue drags, the
# keyboard focus of a resumed session, and the pinned panel's keyboard focus and
# font size with real pointer and key input on a private Mutter display.
set -euo pipefail

repo=$(cd "$(dirname "$0")/.." && pwd)
if [[ ${1:-} != --private-bus ]]; then
  exec dbus-run-session -- bash "$0" --private-bus
fi

command -v mutter >/dev/null || { echo "test-terminal-scroll needs mutter" >&2; exit 1; }
display="agtk-scroll-test-$$"
log=$(mktemp "${TMPDIR:-/tmp}/agtk-scroll-test.XXXXXX")
export AGTK_TEST_DISPLAY="${XDG_RUNTIME_DIR:?XDG_RUNTIME_DIR is required}/$display"
export AGTK_TEST_BUS="${DBUS_SESSION_BUS_ADDRESS:?private session bus is required}"
export GDK_BACKEND=wayland GSK_RENDERER=cairo GTK_A11Y=none GIO_USE_VFS=local GTK_USE_PORTAL=0
mutter --headless --wayland --no-x11 --virtual-monitor 1000x700 \
  --wayland-display "$display" >"$log" 2>&1 &
compositor=$!
cleanup() {
  kill "$compositor" 2>/dev/null || true
  wait "$compositor" 2>/dev/null || true
}
trap cleanup EXIT
for _ in {1..50}; do
  [[ -S "$AGTK_TEST_DISPLAY" ]] && break
  if ! kill -0 "$compositor" 2>/dev/null; then
    cat "$log" >&2
    exit 1
  fi
  sleep 0.1
done
[[ -S "$AGTK_TEST_DISPLAY" ]] || { cat "$log" >&2; exit 1; }

cd "$repo"
cargo test --locked --test native_ui ctrl_scroll -- --ignored --test-threads=1
cargo test --locked --test native_ui clicking_a_brief_row -- --ignored --test-threads=1
cargo test --locked --test native_ui a_comment_box_keeps -- --ignored --test-threads=1
cargo test --locked --test native_ui keys_typed_in_the_pinned_panel -- --ignored --test-threads=1
cargo test --locked --test native_ui text_selected_in_an_agent_terminal -- --ignored --test-threads=1
cargo test --locked --test native_ui a_click_on_a_terminal_link -- --ignored --test-threads=1
cargo test --locked --test native_ui dragging_a_session_to_waiting -- --ignored --test-threads=1
cargo test --locked --test native_ui a_session_the_user_resumes -- --ignored --test-threads=1
cargo test --locked --lib real_touchpad_input -- --ignored --test-threads=1
cargo test --locked --lib fullscreen_wheel_input -- --ignored --test-threads=1
