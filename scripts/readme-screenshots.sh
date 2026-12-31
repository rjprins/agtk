#!/usr/bin/env bash
# Render the README screenshots in a private headless GNOME compositor, with
# demo projects and fake agents. Nothing touches the live instance or the desktop.
#
# Usage: scripts/readme-screenshots.sh [--out DIR]
#   --out DIR  where the PNGs go (default: docs/screenshots)
set -euo pipefail

repo=$(cd "$(dirname "$0")/.." && pwd)
out="$repo/docs/screenshots"
while (($#)); do
  case "$1" in
    --out) out=$2; shift ;;
    -h|--help) sed -n 2,6p "$0"; exit 0 ;;
    *) echo "unknown option: $1" >&2; exit 2 ;;
  esac
  shift
done

command -v mutter >/dev/null || { echo "readme-screenshots needs mutter" >&2; exit 1; }
for tool in sqlite3 jq; do
  command -v "$tool" >/dev/null || { echo "readme-screenshots needs $tool" >&2; exit 1; }
done
"$repo/scripts/build-viewer.sh"
cargo build --quiet --manifest-path "$repo/Cargo.toml" --bins
bin="$repo/target/debug"
mkdir -p "$out"

# Paths show in the pictures, so the demo lives at a short, fixed place.
demo=/tmp/agtk-demo
[[ -e $demo ]] && { echo "$demo exists: remove it or wait for the other run" >&2; exit 1; }
mkdir -m 700 "$demo"
work="$demo/.work"
code="$demo/code"
runtime="${XDG_RUNTIME_DIR:-/tmp}/agtk-shots-$$"
display="agtk-shots-display-$$"
mkdir -p "$runtime" "$work/state" "$work/claude/projects/demo" "$work/codex" "$work/bin" "$work/screens" "$code"

ui_pid="" compositor=""
cleanup() {
  local status=$?
  set +e
  ((status)) && tail -n 20 "$work/mutter.log" "$work/app.log" >&2
  if [[ -S "$runtime/agtk/shots/control.sock" ]]; then
    for id in $(ctl state 2>/dev/null | grep -o '"id":"[^"]*"' | cut -d'"' -f4); do
      ctl session close "$id" >/dev/null 2>&1 || true
    done
  fi
  [[ -n $ui_pid ]] && kill "$ui_pid" 2>/dev/null || true
  # dbus-run-session does not pass the signal on, so stop its whole group.
  [[ -n $compositor ]] && kill -- "-$compositor" 2>/dev/null || true
  rm -rf "$runtime" "$demo"
}
trap cleanup EXIT

# One fake agent for every provider. It prints the screen named by its
# `--screen` argument and, as Claude, reports a model, tokens and a context
# window the way Claude Code would.
cat > "$work/fake-agent" <<'AGENT'
#!/bin/bash
screen="" settings="" conversation=""
while (($#)); do
  case "$1" in
    --screen) screen=$2; shift ;;
    --settings) settings=$2; shift ;;
    --conversation) conversation=$2; shift ;;
  esac
  shift
done
stty -echo 2>/dev/null
# Redraw on a resize or on Enter: a restarted agtk attaches to an empty screen.
draw() { printf '\e[H\e[2J\e[3J'; [[ -n $screen ]] && cat "$screen"; }
trap draw WINCH
draw
if [[ -n $conversation ]]; then
  printf '{"session_id":"%s"}' "$conversation" |
    "$AGTK_DEMO_CTL" session state "$AGTK_SESSION_ID" idle --hook-input >/dev/null 2>&1
  status=$(jq -r '.statusLine.command // empty' "$settings" 2>/dev/null)
  [[ -n $status ]] && jq -n --arg cwd "$PWD" '{model:{id:"claude-opus-5-5",display_name:"Opus 5.5"},
    effort:{level:"high"},context_window:{context_window_size:200000},workspace:{project_dir:$cwd}}' |
    sh -c "$status"
fi
while :; do if read -r _; then draw; else sleep 1; fi; done
AGENT
chmod 700 "$work/fake-agent"
for name in claude codex gemini agy; do ln -s "$work/fake-agent" "$work/bin/$name"; done
# Shells start with a short prompt and no user configuration.
printf '%s\n' "PS1='\[\e[1;34m\]\W\[\e[0m\] \$ '" > "$work/bashrc"
mkdir -p "$work/shell"
cat > "$work/shell/bash" <<SHELL
#!/bin/sh
[ \$# -eq 0 ] && exec /bin/bash --rcfile "$work/bashrc" -i
exec /bin/bash "\$@"
SHELL
chmod 700 "$work/shell/bash"

cat > "$work/fake-az" <<'AZ'
#!/bin/sh
case "$1 $2 $3" in
  'account show --query') echo 'you@example.com' ;;
  'repos pr list') cat "$AGTK_AZURE_PRS_FILE" ;;
  'repos pr work-item') printf '%s\n' '[{"id":2417,"fields":{"System.WorkItemType":"Product Backlog Item","System.Title":"Page through orders with a cursor"}}]' ;;
  'devops invoke --org') cat "$AGTK_AZURE_THREADS_FILE" ;;
  *) echo 'unexpected az command' >&2; exit 2 ;;
esac
AZ
chmod 700 "$work/fake-az"

# Usage fixtures: no real sign-ins and no outgoing usage requests.
cat > "$work/bin/curl" <<'CURL'
#!/bin/sh
cat >/dev/null
for url in "$@"; do :; done
reset=$(( $(date +%s) + 7200 ))
case "$url" in
  https://api.anthropic.com/api/oauth/usage)
    printf '{"five_hour":{"utilization":31,"resets_at":%s},"seven_day":{"utilization":44,"resets_at":%s}}' "$reset" "$reset" ;;
  https://chatgpt.com/backend-api/wham/usage)
    printf '{"rate_limit":{"primary_window":{"used_percent":12,"limit_window_seconds":18000,"reset_at":%s},"secondary_window":{"used_percent":37,"limit_window_seconds":604800,"reset_at":%s}}}' "$reset" "$reset" ;;
  *) exit 1 ;;
esac
CURL
chmod 700 "$work/bin/curl"
printf '%s\n' '{"tokens":{"access_token":"demo-fixture"}}' > "$work/codex/auth.json"
printf '%s\n' '{"claudeAiOauth":{"accessToken":"demo-fixture"}}' > "$work/claude/.credentials.json"
printf '%s\n' '{"models":[{"slug":"gpt-5.5-codex","display_name":"GPT-5.5-Codex","visibility":"list","priority":1,"supported_reasoning_levels":[{"effort":"low"},{"effort":"medium"},{"effort":"high"}]}]}' > "$work/codex/models_cache.json"

# Two demo repositories. orders-api has a worktree per task and an Azure remote.
git_demo() { git -C "$1" -c user.name="Demo" -c user.email=demo@example.com "${@:2}"; }
api="$code/orders-api"
git init -q -b main "$api"
mkdir -p "$api/src/orders" "$api/tests"
cat > "$api/src/orders/api.py" <<'PY'
from .store import query_orders


def fetch_orders(offset=0):
    rows = query_orders(offset=offset, limit=50)
    return {"orders": rows}
PY
cat > "$api/src/orders/store.py" <<'PY'
def query_orders(offset=0, limit=50, after=None):
    ...
PY
cat > "$api/tests/test_orders.py" <<'PY'
def test_first_page(client):
    assert len(client.get("/orders").json()["orders"]) == 50
PY
printf '# orders-api\n\nThe orders service.\n' > "$api/README.md"
git_demo "$api" add .
git_demo "$api" commit -q -m "Add the orders endpoint"
git -C "$api" remote add origin https://dev.azure.com/example/shop/_git/orders-api
git -C "$api" update-ref refs/remotes/origin/main HEAD

cursor="$code/orders-api-cursor-pagination"
git -C "$api" worktree add -q -b cursor-pagination "$cursor"
cat > "$cursor/src/orders/api.py" <<'PY'
from .cursor import decode_cursor, encode_cursor, cursor_from_offset
from .store import query_orders


def fetch_orders(cursor=None, offset=None, page_size=50):
    if offset is not None:
        cursor = cursor_from_offset(offset)
    rows = query_orders(after=decode_cursor(cursor), limit=page_size)
    return {
        "orders": rows,
        "next_cursor": encode_cursor(rows[-1].id) if rows else None,
    }
PY
cat > "$cursor/src/orders/cursor.py" <<'PY'
import base64


def encode_cursor(order_id):
    return base64.urlsafe_b64encode(str(order_id).encode()).decode()


def decode_cursor(cursor):
    if cursor is None:
        return None
    return int(base64.urlsafe_b64decode(cursor.encode()))
PY
git_demo "$cursor" add .
git_demo "$cursor" commit -q -m "Page through orders with a cursor"
cat >> "$cursor/tests/test_orders.py" <<'PY'


def test_next_cursor_reaches_the_second_page(client):
    first = client.get("/orders").json()
    second = client.get("/orders", params={"cursor": first["next_cursor"]}).json()
    assert second["orders"][0]["id"] > first["orders"][-1]["id"]


def test_offset_still_works(client):
    assert client.get("/orders", params={"offset": 50}).status_code == 200
PY
git_demo "$cursor" add tests/test_orders.py
cat >> "$cursor/src/orders/cursor.py" <<'PY'


def cursor_from_offset(offset):
    # Old clients still send an offset; turn it into a cursor.
    return encode_cursor(offset)
PY
printf 'Ask Sanne whether mobile still sends offset.\n' > "$cursor/NOTES.md"

retry="$code/orders-api-retry-backoff"
git -C "$api" worktree add -q -b retry-backoff "$retry"
review="$code/orders-api-pr-4230"
git -C "$api" worktree add -q --detach "$review"

web="$code/web-dashboard"
git init -q -b main "$web"
mkdir -p "$web/src"
printf 'export const theme = "light";\n' > "$web/src/theme.ts"
git_demo "$web" add .
git_demo "$web" commit -q -m "Start the dashboard"

cat > "$work/azure-prs.json" <<JSON
[{"pullRequestId":4217,"title":"Page through orders with a cursor","sourceRefName":"refs/heads/cursor-pagination","targetRefName":"refs/heads/main","creationDate":"2026-12-09T10:00:00Z","isDraft":false,"createdBy":{"displayName":"Demo","uniqueName":"you@example.com"},"lastMergeSourceCommit":{"commitId":"0123456789abcdef"},"mergeStatus":"succeeded","reviewers":[{"displayName":"Sanne","uniqueName":"sanne@example.com","vote":10}]},
 {"pullRequestId":4230,"title":"Retry transient queue failures with backoff","sourceRefName":"refs/heads/queue-retries","targetRefName":"refs/heads/main","creationDate":"2026-12-10T08:00:00Z","isDraft":false,"createdBy":{"displayName":"Sanne","uniqueName":"sanne@example.com"},"lastMergeSourceCommit":{"commitId":"fedcba9876543210"},"mergeStatus":"succeeded","reviewers":[{"displayName":"Demo","uniqueName":"you@example.com","vote":0}]},
 {"pullRequestId":4233,"title":"Show order totals in the customer's currency","sourceRefName":"refs/heads/currency-totals","targetRefName":"refs/heads/main","creationDate":"2026-12-10T09:30:00Z","isDraft":true,"createdBy":{"displayName":"Joris","uniqueName":"joris@example.com"},"lastMergeSourceCommit":{"commitId":"aaaabbbbccccdddd"},"mergeStatus":"succeeded","reviewers":[]}]
JSON
echo '{"value":[]}' > "$work/azure-threads.json"

# What each agent's terminal shows.
e=$'\e'
B="$e[1m" D="$e[2m" R="$e[0m" G="$e[32m" RD="$e[31m" Y="$e[33m" C="$e[36m" M="$e[35m"
cat > "$work/screens/cursor" <<EOF
${B}> Make the orders endpoint page with a cursor. Old clients still send offset,
  so keep that working. Then run the tests.${R}

${M}●${R} ${B}Read${R} src/orders/api.py ${D}(6 lines)${R}
${M}●${R} ${B}Read${R} tests/test_orders.py ${D}(2 lines)${R}
${M}●${R} ${B}Write${R} src/orders/cursor.py ${D}(+16)${R}
${M}●${R} ${B}Edit${R} src/orders/api.py
  ${RD}-  def fetch_orders(offset=0):${R}
  ${RD}-      rows = query_orders(offset=offset, limit=50)${R}
  ${RD}-      return {"orders": rows}${R}
  ${G}+  def fetch_orders(cursor=None, offset=None, page_size=50):${R}
  ${G}+      if offset is not None:${R}
  ${G}+          cursor = cursor_from_offset(offset)${R}
  ${G}+      rows = query_orders(after=decode_cursor(cursor), limit=page_size)${R}
  ${G}+      return {"orders": rows, "next_cursor": ...}${R}
${M}●${R} ${B}Edit${R} tests/test_orders.py ${D}(+10)${R}
${M}●${R} ${B}Bash${R} pytest tests/test_orders.py -q
  ${G}3 passed${R} in 0.41s

The endpoint now pages with a cursor and returns ${C}next_cursor${R}. A call
with ${C}offset${R} is turned into a cursor first, so old clients keep working.

I staged the tests. The offset fallback in ${C}src/orders/cursor.py:16${R} is
not staged yet: shall I stage it and push to PR #4217?

${B}>${R}
EOF
cat > "$work/screens/retry" <<EOF
${B}> Retry transient queue failures with exponential backoff${R}

${C}•${R} Explored
  └ Read consumer.py, settings.py

${C}•${R} I'll wrap the publish call in a retry with jittered backoff
  and cap it at five attempts.

  ${Y}Allow command?${R}

  ${B}$ pip install tenacity${R}

  ${B}› 1. Yes, run it${R}
    2. Yes, and don't ask again for pip
    3. No, tell Codex what to do differently
EOF
cat > "$work/screens/review" <<EOF
${B}> Review PR 4230${R}

${M}●${R} ${B}Bash${R} git diff origin/main...HEAD --stat
  src/queue/consumer.py | 41 ++++++++++++++-----
  tests/test_consumer.py | 58 +++++++++++++++++++++++++
${M}●${R} ${B}Read${R} src/queue/consumer.py
${M}●${R} ${B}Grep${R} "max_attempts" ${D}(4 matches)${R}

${D}✻ Reviewing the retry loop…${R}
EOF
cat > "$work/screens/assistant" <<EOF
${B}> What needs me this morning?${R}

1. ${B}Sanne's PR 4230${R} waits for
   your review. A review session
   is already reading it.
2. ${B}retry backoff${R} asks to
   install ${C}tenacity${R}.
3. ${B}cursor pagination${R} is done
   and asks whether to push.

It's all in your brief.

${B}>${R} 
EOF
cat > "$work/screens/tooltips" <<EOF
${B}> Show the order count in the chart tooltip${R}

✦ I updated ${C}src/charts/OrdersChart.tsx${R} so the tooltip shows the
  count and the day's revenue. The build passes.
EOF
cat > "$work/screens/darkmode" <<EOF
${B}> Add a dark theme that follows the system setting${R}

  Reading src/theme.ts
  Editing src/theme.ts

${D}⠋ Working${R}
EOF

# Conversations for the reader view and the resume dialog.
cat > "$work/claude/projects/demo/demo-cursor.jsonl" <<JSONL
{"type":"user","uuid":"r1","parentUuid":null,"cwd":"$cursor","gitBranch":"cursor-pagination","sessionId":"demo-cursor","message":{"role":"user","content":"Make the orders endpoint page with a cursor. Old clients still send offset, so keep that working. Then run the tests."}}
{"type":"assistant","uuid":"r2","parentUuid":"r1","message":{"id":"m1","role":"assistant","model":"claude-opus-5-5","usage":{"input_tokens":8,"cache_read_input_tokens":38000,"cache_creation_input_tokens":2100,"output_tokens":420},"content":[{"type":"tool_use","id":"t1","name":"Read","input":{"file_path":"$cursor/src/orders/api.py"}}]}}
{"type":"user","uuid":"r3","parentUuid":"r2","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"1\tfrom .store import query_orders\n2\t\n3\t\n4\tdef fetch_orders(offset=0):\n5\t    rows = query_orders(offset=offset, limit=50)\n6\t    return {\"orders\": rows}"}]}}
{"type":"assistant","uuid":"r4","parentUuid":"r3","message":{"id":"m2","role":"assistant","model":"claude-opus-5-5","usage":{"input_tokens":6,"cache_read_input_tokens":40100,"cache_creation_input_tokens":900,"output_tokens":610},"content":[{"type":"tool_use","id":"t2","name":"Write","input":{"file_path":"$cursor/src/orders/cursor.py","content":"..."}}]}}
{"type":"user","uuid":"r5","parentUuid":"r4","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t2","content":"File created."}]}}
{"type":"assistant","uuid":"r6","parentUuid":"r5","message":{"id":"m3","role":"assistant","model":"claude-opus-5-5","usage":{"input_tokens":6,"cache_read_input_tokens":41000,"cache_creation_input_tokens":700,"output_tokens":380},"content":[{"type":"tool_use","id":"t3","name":"Edit","input":{"file_path":"$cursor/src/orders/api.py","old_string":"def fetch_orders(offset=0):","new_string":"def fetch_orders(cursor=None, offset=None, page_size=50):"}}]}}
{"type":"user","uuid":"r7","parentUuid":"r6","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t3","content":"The file was updated."}]}}
{"type":"assistant","uuid":"r8","parentUuid":"r7","message":{"id":"m4","role":"assistant","model":"claude-opus-5-5","usage":{"input_tokens":6,"cache_read_input_tokens":41700,"cache_creation_input_tokens":500,"output_tokens":150},"content":[{"type":"tool_use","id":"t4","name":"Bash","input":{"command":"pytest tests/test_orders.py -q","description":"Run the orders tests"}}]}}
{"type":"user","uuid":"r9","parentUuid":"r8","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t4","content":"3 passed in 0.41s"}]}}
{"type":"assistant","uuid":"r10","parentUuid":"r9","message":{"id":"m5","role":"assistant","model":"claude-opus-5-5","usage":{"input_tokens":6,"cache_read_input_tokens":42200,"cache_creation_input_tokens":300,"output_tokens":520},"content":[{"type":"text","text":"The endpoint now pages with a **cursor**, and \`offset\` still works:\n\n1. \`fetch_orders\` takes \`cursor\` and \`page_size\`.\n2. A call with \`offset\` is turned into a cursor first, so old clients keep working.\n3. The response carries \`next_cursor\`.\n\n| Parameter | Status |\n|---|---|\n| \`cursor\` | new |\n| \`offset\` | still accepted |\n\n\`\`\`python\ndef encode_cursor(order_id):\n    return base64.urlsafe_b64encode(str(order_id).encode()).decode()\n\`\`\`\n\nAll three tests pass. Shall I push to PR #4217?"}]}}
{"type":"system","subtype":"turn_duration","durationMs":52000,"uuid":"r11","parentUuid":"r10"}
{"type":"user","uuid":"r12","parentUuid":"r11","message":{"role":"user","content":"Should we log a warning when someone still uses offset?"}}
{"type":"assistant","uuid":"r13","parentUuid":"r12","message":{"id":"m6","role":"assistant","model":"claude-opus-5-5","usage":{"input_tokens":6,"cache_read_input_tokens":43000,"cache_creation_input_tokens":200,"output_tokens":160},"content":[{"type":"text","text":"Yes, once per client rather than on every call. A warning on every request would flood the logs during the migration.\n\nI'd add it next to the conversion, with the client id in the message, so you can see who still has to move."}]}}
JSONL
day=$(date +%Y/%m/%d)
mkdir -p "$work/codex/sessions/$day"
printf '%s\n' \
  "{\"type\":\"session_meta\",\"payload\":{\"id\":\"demo-index\",\"cwd\":\"$api\"}}" \
  '{"type":"response_item","payload":{"role":"user","content":"Add an index for the orders lookup by customer"}}' \
  '{"type":"response_item","payload":{"role":"assistant","content":"Added the index and a migration test."}}' \
  > "$work/codex/sessions/$day/rollout-demo-index.jsonl"
printf '%s\n' \
  "{\"type\":\"user\",\"sessionId\":\"demo-flaky\",\"cwd\":\"$api\",\"gitBranch\":\"main\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"Find out why test_first_page fails on CI but not locally\"}]}}" \
  > "$work/claude/projects/demo/demo-flaky.jsonl"
printf '%s\n' \
  "{\"type\":\"user\",\"sessionId\":\"demo-currency\",\"cwd\":\"$web\",\"gitBranch\":\"main\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"Format totals with the customer's currency\"}]}}" \
  > "$work/claude/projects/demo/demo-currency.jsonl"

export WAYLAND_DISPLAY="$display" GDK_BACKEND=wayland GSK_RENDERER=cairo
export AGTK_INSTANCE=shots AGTK_RUNTIME_ROOT="$runtime" AGTK_STATE_ROOT="$work/state"
export CLAUDE_CONFIG_DIR="$work/claude" CODEX_HOME="$work/codex"
export AGTK_CLAUDE_BIN="$work/bin/claude" AGTK_CODEX_BIN="$work/bin/codex"
export AGTK_GEMINI_BIN="$work/bin/gemini" AGTK_ANTIGRAVITY_BIN="$work/bin/agy"
export AGTK_GITHUB_BIN=/bin/false AGTK_AZURE_BIN="$work/fake-az" AGTK_AZURE_PRS_FILE="$work/azure-prs.json"
export AGTK_AZURE_THREADS_FILE="$work/azure-threads.json" AGTK_EMACSCLIENT=/bin/true
export AGTK_DEMO_CTL="$bin/agtkctl" SHELL="$work/shell/bash" PATH="$work/bin:$PATH"

ctl() { "$bin/agtkctl" --instance shots "$@"; }
id_of() { ctl state | jq -r --arg name "$1" '[.. | objects | select(.name? == $name and .id?)][0].id'; }
db="$work/state/agtk/shots/agtk.db"
pref() { sqlite3 "$db" "insert or replace into preferences(key, data) values ('$1', '$2')"; }

setsid dbus-run-session -- mutter --headless --wayland --no-x11 --virtual-monitor 1600x1000 \
  --wayland-display "$display" >"$work/mutter.log" 2>&1 &
compositor=$!
for _ in $(seq 50); do [[ -S "${XDG_RUNTIME_DIR:-/tmp}/$display" ]] && break; sleep 0.2; done

start_ui() {
  "$bin/agtk" >>"$work/app.log" 2>&1 &
  ui_pid=$!
  for _ in $(seq 100); do ctl state >/dev/null 2>&1 && break; sleep 0.1; done
  sleep 1
}
restart_ui() {
  kill "$ui_pid"; wait "$ui_pid" 2>/dev/null || true
  start_ui
  for id in $(ctl state | jq -r '.. | objects | select(.kind? and .kind != "shell") | .id'); do
    ctl session input "$id" --text "" >/dev/null
  done
  set_states
}
# The Enter that redraws an agent also marks it busy, so states are set again.
set_states() {
  local name
  [[ $(id_of "dark mode") == null ]] && return
  sleep 1.5
  for name in "chart tooltips" assistant; do
    ctl session state "$(id_of "$name")" busy >/dev/null
    ctl session state "$(id_of "$name")" ready >/dev/null
  done
  ctl session state "$(id_of "retry backoff")" waiting >/dev/null
  ctl session state "$(id_of "review PR 4230")" busy >/dev/null
  ctl session state "$(id_of "dark mode")" busy >/dev/null
  printf '{"session_id":"demo-cursor"}' |
    ctl session state "$(id_of "cursor pagination")" idle --hook-input >/dev/null
}
capture() {
  local path
  path=$(ctl ui capture | jq -r .path)
  cp "$path" "$out/$1.png"
  echo "$out/$1.png"
}
wait_rendered() {
  for _ in $(seq 50); do
    ctl ui inspect | grep -q '"label":"rendered:' && return
    sleep 0.1
  done
  echo "$1 did not render" >&2
  exit 1
}

start_ui
pref windowSize '{"width":1440,"height":880,"maximized":false}'
restart_ui

agent() { # KIND NAME CWD SCREEN [CONVERSATION]
  local args=(--kind "$1" --name "$2" --cwd "$3" --arg --screen --arg "$work/screens/$4")
  [[ -n ${5:-} ]] && args+=(--arg --conversation --arg "$5")
  ctl session create "${args[@]}" >/dev/null
}
agent claude "assistant" "$api" assistant
agent claude "cursor pagination" "$cursor" cursor demo-cursor
agent codex "retry backoff" "$retry" retry
agent claude "review PR 4230" "$review" review
ctl session create --kind shell --name "tests" --cwd "$cursor" >/dev/null
agent gemini "chart tooltips" "$web" tooltips
agent antigravity "dark mode" "$web" darkmode
# A project whose last session closed, so the sidebar lists it as inactive.
mkdir -p "$code/billing-prototype"
ctl session create --kind shell --name "billing" --cwd "$code/billing-prototype" >/dev/null
ctl session close "$(id_of billing)" >/dev/null
sleep 2

main_id=$(id_of "cursor pagination")
tests_id=$(id_of tests)
ctl session input "$tests_id" --text "clear; git status --short; git log --oneline -3" >/dev/null
set_states

# 1. The main window: sessions, an agent, its changes and the status bar.
ctl session select "$main_id" >/dev/null
ctl ui show changes >/dev/null
sleep 3
capture overview
# The same in dark style, for readers with a dark theme.
ADW_DEBUG_COLOR_SCHEME=prefer-dark restart_ui
ctl session select "$main_id" >/dev/null
sleep 3
capture overview-dark
restart_ui
ctl session select "$main_id" >/dev/null

# 2. A diff of the agent's work, next to the Changes sidebar.
ctl ui diff "$main_id" --scope committed --path src/orders/api.py >/dev/null
wait_rendered "The diff"
sleep 1.5
capture changes

# 3. An assistant pinned beside the work, with its daily brief.
ctl brief post --json '{"links":[{"label":"Calendar","url":"https://calendar.example.com"},{"label":"Tasks","url":"https://tasks.example.com"}],"items":[
  {"id":"ado-pr:4230","section":"Waiting on you","text":"Review Sanne'"'"'s PR 4230: retry queue failures with backoff","link":"https://dev.azure.com/example/shop/_git/orders-api/pullrequest/4230"},
  {"id":"agent:retry","section":"Waiting on you","text":"retry backoff asks to install tenacity"},
  {"id":"agent:cursor","section":"Waiting on you","text":"cursor pagination is done: push to PR 4217?"},
  {"id":"cal:standup","section":"Today","text":"09:30 Stand-up"},
  {"id":"cal:review","section":"Today","text":"14:00 Sprint review"},
  {"id":"todo:1","section":"Tasks","text":"Ask Sanne whether mobile still sends offset"}]}' >/dev/null
ctl session pin "$(id_of assistant)" >/dev/null
ctl session select "$main_id" >/dev/null
ctl ui show brief >/dev/null
ctl nudge "Sanne's PR 4230 waits for your review" >/dev/null
sleep 2.5
capture assistant
ctl nudge --clear >/dev/null
ctl session unpin >/dev/null

# 4. The reader view of the first conversation.
restart_ui
ctl session select "$main_id" >/dev/null
ctl ui show reader >/dev/null
sleep 3
capture reader


# 5. Dialogs: launch, resume, pull requests.
pref quickLaunch "{\"kind\":\"claude\",\"cwd\":\"$api\",\"projectRoot\":\"$api\",\"worktreePath\":\"$api\"}"
for shot in launch:launch resume:agents pull-requests:pull-requests; do
  restart_ui
  ctl session select "$main_id" >/dev/null
  ctl ui show "${shot#*:}" >/dev/null
  sleep 2
  capture "${shot%%:*}"
done

