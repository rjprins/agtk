#!/usr/bin/env bash
# Render agtk in a private headless GNOME compositor and capture every surface.
# Nothing touches the live instance or the desktop.
#
# Usage: scripts/ui-preview.sh [--dark] [--keep] [--font-size N] [SURFACE...]
#   SURFACE: main status changes files brief launch appearance shortcuts search worktrees agents
#            pull-requests review-settings claude-models close-session focus reader asks phone (default: all)
#   --keep   leave the instance running and print how to drive it
set -euo pipefail

repo=$(cd "$(dirname "$0")/.." && pwd)
dark=0 keep=0 font_size=""
surfaces=()
while (($#)); do
  case "$1" in
    --dark) dark=1 ;;
    --keep) keep=1 ;;
    --font-size) font_size=$2; shift ;;
    -h|--help) sed -n 2,9p "$0"; exit 0 ;;
    *) surfaces+=("$1") ;;
  esac
  shift
done
((${#surfaces[@]})) || surfaces=(main changes files brief launch appearance shortcuts search worktrees agents pull-requests review-settings claude-models close-session focus reader asks phone)

command -v mutter >/dev/null || { echo "ui-preview needs mutter" >&2; exit 1; }
"$repo/scripts/build-viewer.sh"
cargo build --quiet --manifest-path "$repo/Cargo.toml" --bins
bin="$repo/target/debug"

# Unix sockets need a short path, so runtime files live under XDG_RUNTIME_DIR.
work=$(mktemp -d "${TMPDIR:-/tmp}/agtk-preview.XXXXXX")
runtime="${XDG_RUNTIME_DIR:-/tmp}/agtk-run-$$"
display="agtk-preview-$$"
out="$work/captures"
mkdir -p "$runtime" "$out" "$work/state" "$work/claude" "$work/codex"

pids=()
compositor=""
cleanup() {
  if ((keep)); then return; fi
  if [[ -S "$runtime/agtk/preview/control.sock" ]]; then
    for id in $(ctl state 2>/dev/null | grep -o '"id":"[^"]*"' | cut -d'"' -f4); do
      ctl session close "$id" >/dev/null 2>&1 || true
    done
  fi
  for pid in "${pids[@]}"; do kill "$pid" 2>/dev/null || true; done
  # dbus-run-session does not pass the signal on, so stop its whole group.
  [[ -n $compositor ]] && kill -- "-$compositor" 2>/dev/null || true
  rm -rf "$runtime"
}
trap cleanup EXIT

# Fake providers so no real agent starts.
cat > "$work/fake-agent" <<'AGENT'
#!/bin/sh
printf '\033[1m%s\033[0m ready in %s\n\n❯ ' "$(basename "$0")" "$PWD"
exec cat
AGENT
chmod 700 "$work/fake-agent"
ln -s "$work/fake-agent" "$work/claude-bin"
ln -s "$work/fake-agent" "$work/codex-bin"
cat > "$work/fake-az" <<'AZ'
#!/bin/sh
case "$1 $2 $3" in
  'account show --query') echo 'reviewer@example.com' ;;
  'repos pr list') cat "$AGTK_AZURE_PRS_FILE" ;;
  'repos pr work-item') printf '%s\n' '[{"id":2417,"fields":{"System.WorkItemType":"Product Backlog Item","System.Title":"Implement cursor pagination"}}]' ;;
  'devops invoke --org') cat "$AGTK_AZURE_THREADS_FILE" ;;
  *) echo 'unexpected az command' >&2; exit 2 ;;
esac
AZ
chmod 700 "$work/fake-az"
cat > "$work/fake-tailscale" <<'TAILSCALE'
#!/bin/sh
echo '{"BackendState":"Running","Self":{"UserID":1,"DNSName":"laptop.example.ts.net."},"User":{"1":{"LoginName":"me@example.com"}}}'
TAILSCALE
chmod 700 "$work/fake-tailscale"

# A demo repository with an Azure remote and two extra worktrees.
project="$work/demo-service"
git init -q -b main "$project"
mkdir -p "$project/src"
cat > "$project/src/orders.py" <<'PY'
def fetch_orders(cursor=None):
    return query_orders(cursor=cursor)
PY
git -C "$project" add src/orders.py
git -C "$project" -c user.name=Demo -c user.email=demo@example.com commit -q -m "Add orders endpoint"
git -C "$project" remote add origin https://dev.azure.com/org/project/_git/demo-service
git -C "$project" worktree add -q -b pagination-cursor "$work/demo-service-pagination-cursor"
git -C "$project" worktree add -q -b retry-backoff "$work/demo-service-retry-backoff"
feature="$work/demo-service-pagination-cursor"
git -C "$feature" config user.name Demo
git -C "$feature" config user.email demo@example.com
cat > "$feature/src/orders.py" <<'PY'
def fetch_orders(cursor=None, page_size=50):
    return query_orders(cursor=cursor, limit=page_size)
PY
git -C "$feature" add src/orders.py
git -C "$feature" commit -q -m "Add cursor pagination"
cat >> "$feature/src/orders.py" <<'PY'

def next_cursor(rows):
    return rows[-1].id if rows else None
PY
git -C "$feature" add src/orders.py
git -C "$feature" commit -q -m "Return next page cursor"
cat > "$feature/src/staged.py" <<'PY'
def staged_example():
    return "ready"
PY
git -C "$feature" add src/staged.py
cat >> "$feature/src/orders.py" <<'PY'

# Local query instrumentation.
PY
cat > "$feature/notes.txt" <<'TXT'
Untracked preview file.
TXT
cat > "$work/azure-prs.json" <<JSON
[{"pullRequestId":4217,"title":"Use cursor pagination for the orders endpoint","sourceRefName":"refs/heads/pagination-cursor","targetRefName":"refs/heads/main","creationDate":"2026-09-22T10:00:00Z","isDraft":false,"createdBy":{"displayName":"A Colleague","uniqueName":"colleague@example.com"},"lastMergeSourceCommit":{"commitId":"0123456789abcdef"},"mergeStatus":"succeeded","reviewers":[]},
 {"pullRequestId":4230,"title":"Retry transient queue failures with backoff","sourceRefName":"refs/heads/retry-backoff","targetRefName":"refs/heads/main","creationDate":"2026-09-23T08:00:00Z","isDraft":true,"createdBy":{"displayName":"Another Colleague","uniqueName":"other@example.com"},"lastMergeSourceCommit":{"commitId":"fedcba9876543210"},"mergeStatus":"succeeded","reviewers":[]}]
JSON
# A push, so the PRs were updated after they were created.
cat > "$work/azure-threads.json" <<'JSON'
{"value":[{"id":1,"publishedDate":"2026-09-24T09:30:00Z","lastUpdatedDate":"2026-09-24T09:30:00Z","properties":{"CodeReviewThreadType":{"$value":"RefUpdate"}},"comments":[{"id":1,"commentType":"system","content":"Branch updated","publishedDate":"2026-09-24T09:30:00Z"}]}]}
JSON

# Recent provider conversations for the restore dialog.
day=$(date +%Y/%m/%d)
mkdir -p "$work/codex/sessions/$day" "$work/claude/projects/demo"
printf '%s\n' \
  "{\"type\":\"session_meta\",\"payload\":{\"id\":\"codex-preview-1\",\"cwd\":\"$project\"}}" \
  '{"type":"response_item","payload":{"role":"user","content":"Add an index for the orders lookup"}}' \
  '{"type":"response_item","payload":{"role":"assistant","content":"Added the index and a migration test."}}' \
  > "$work/codex/sessions/$day/rollout-preview.jsonl"
printf '%s\n' \
  "{\"type\":\"user\",\"sessionId\":\"claude-preview-1\",\"cwd\":\"$feature\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"Explain why the cursor test is flaky\"}]}}" \
  > "$work/claude/projects/demo/claude-preview-1.jsonl"
# A conversation for the reader view of the Claude session.
cat > "$work/claude/projects/demo/reader-preview-1.jsonl" <<JSONL
{"type":"user","uuid":"r1","parentUuid":null,"message":{"role":"user","content":"Make the orders endpoint use cursor pagination. Keep the old offset parameter working for now."}}
{"type":"assistant","uuid":"r2","parentUuid":"r1","message":{"role":"assistant","content":[{"type":"thinking","thinking":"Look at the endpoint and its tests first."}]}}
{"type":"assistant","uuid":"r3","parentUuid":"r2","message":{"role":"assistant","content":[{"type":"tool_use","id":"t1","name":"Read","input":{"file_path":"$project/src/orders.py"}}]}}
{"type":"user","uuid":"r4","parentUuid":"r3","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"1\tdef fetch_orders(cursor=None):\n2\t    return query_orders(cursor=cursor)"}]}}
{"type":"assistant","uuid":"r5","parentUuid":"r4","message":{"role":"assistant","content":[{"type":"tool_use","id":"t2","name":"Bash","input":{"command":"pytest tests/test_orders.py -q","description":"Run the orders tests"}}]}}
{"type":"user","uuid":"r6","parentUuid":"r5","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t2","is_error":true,"content":"FAILED tests/test_orders.py::test_offset - KeyError: 'limit'"}]}}
{"type":"assistant","uuid":"r6b","parentUuid":"r6","thinkingDisplay":"updates","message":{"role":"assistant","content":[{"type":"thinking","thinking":"The offset test fails because the \`limit\` key is gone. I'm adding both parameters to \`fetch_orders\`.\n\n"}]}}
{"type":"assistant","uuid":"r7","parentUuid":"r6b","message":{"role":"assistant","content":[{"type":"tool_use","id":"t3","name":"Edit","input":{"file_path":"$project/src/orders.py","old_string":"def fetch_orders(cursor=None):","new_string":"def fetch_orders(cursor=None, offset=None, page_size=50):"}}]}}
{"type":"user","uuid":"r8","parentUuid":"r7","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t3","content":"The file was updated."}]}}
{"type":"assistant","uuid":"r9","parentUuid":"r8","message":{"role":"assistant","content":[{"type":"text","text":"The endpoint now pages with a **cursor**, and \`offset\` still works:\n\n1. \`fetch_orders\` takes \`cursor\` and \`page_size\`.\n2. An \`offset\` call is turned into a cursor, so old clients keep working.\n3. The response carries \`next_cursor\`.\n\n| Parameter | Status |\n|---|---|\n| \`cursor\` | new |\n| \`offset\` | deprecated |\n\n\`\`\`python\ndef next_cursor(rows):\n    return rows[-1].id if rows else None\n\`\`\`\n\nThe failing \`test_offset\` passes again."}]}}
{"type":"system","subtype":"turn_duration","durationMs":48000,"uuid":"r10","parentUuid":"r9"}
{"type":"user","uuid":"r11","parentUuid":"r10","message":{"role":"user","content":"Nice. Should we log a warning when someone still uses offset?"}}
{"type":"assistant","uuid":"r12","parentUuid":"r11","message":{"role":"assistant","content":[{"type":"text","text":"Yes, once per client rather than on every call. A warning on every request would flood the logs during the migration.\n\nI'd add it next to the conversion, with the client id in the message, so you can see who still has to move."}]}}
JSONL

export WAYLAND_DISPLAY="$display" GDK_BACKEND=wayland GSK_RENDERER=cairo
export AGTK_INSTANCE=preview AGTK_RUNTIME_ROOT="$runtime" AGTK_STATE_ROOT="$work/state"
export CLAUDE_CONFIG_DIR="$work/claude" CODEX_HOME="$work/codex"
export AGTK_CLAUDE_BIN="$work/claude-bin" AGTK_CODEX_BIN="$work/codex-bin"
export AGTK_TAILSCALE_BIN="$work/fake-tailscale"
export AGTK_GITHUB_BIN=/bin/false AGTK_AZURE_BIN="$work/fake-az" AGTK_AZURE_PRS_FILE="$work/azure-prs.json"
export AGTK_AZURE_THREADS_FILE="$work/azure-threads.json" AGTK_EMACSCLIENT=/bin/true
((dark)) && export ADW_DEBUG_COLOR_SCHEME=prefer-dark

# Usage preview fixtures: no real sign-ins and no outgoing usage requests.
mkdir -p "$work/bin"
cat > "$work/bin/curl" <<'CURL'
#!/bin/sh
cat >/dev/null
for url in "$@"; do :; done
reset=$(( $(date +%s) + 7200 ))
case "$url" in
  https://api.anthropic.com/api/oauth/usage)
    printf '{"five_hour":{"utilization":18,"resets_at":%s},"seven_day":{"utilization":39,"resets_at":%s}}' "$reset" "$reset" ;;
  https://chatgpt.com/backend-api/wham/usage)
    printf '{"rate_limit":{"primary_window":{"used_percent":28,"limit_window_seconds":18000,"reset_at":%s},"secondary_window":{"used_percent":54,"limit_window_seconds":604800,"reset_at":%s}}}' "$reset" "$reset" ;;
  *) exit 1 ;;
esac
CURL
chmod 700 "$work/bin/curl"
export PATH="$work/bin:$PATH"
printf '%s\n' '{"tokens":{"access_token":"preview-fixture"}}' > "$work/codex/auth.json"
# The launch and review settings model pickers read Codex's model cache.
printf '%s\n' '{"models":[{"slug":"gpt-preview","display_name":"GPT-Preview","visibility":"list","priority":1,"supported_reasoning_levels":[{"effort":"low"},{"effort":"medium"},{"effort":"high"}]},{"slug":"gpt-preview-mini","display_name":"GPT-Preview-Mini","visibility":"list","priority":2,"supported_reasoning_levels":[{"effort":"low"}]}]}' > "$work/codex/models_cache.json"
printf '%s\n' '{"claudeAiOauth":{"accessToken":"preview-fixture"}}' > "$work/claude/.credentials.json"

ctl() { "$bin/agtkctl" --instance preview "$@"; }
id_of() { ctl state | grep -o "\"id\":\"[^\"]*\"[^}]*\"name\":\"$1\"" | head -1 | cut -d'"' -f4; }

setsid dbus-run-session -- mutter --headless --wayland --no-x11 --virtual-monitor 1400x900 \
  --wayland-display "$display" >"$work/mutter.log" 2>&1 &
compositor=$!
for _ in $(seq 50); do [[ -S "${XDG_RUNTIME_DIR:-/tmp}/$display" ]] && break; sleep 0.2; done

start_ui() {
  "$bin/agtk" >>"$work/app.log" 2>&1 &
  ui_pid=$!
  for _ in $(seq 100); do ctl state >/dev/null 2>&1 && break; sleep 0.1; done
  sleep 1
}
start_ui

ctl session create --kind claude --cwd "$project" --project-root "$project" --worktree-path "$project" --name "demo-service" >/dev/null
ctl session create --kind codex --cwd "$feature" --project-root "$project" --worktree-path "$feature" --name "cursor pagination" >/dev/null
ctl session create --kind shell --cwd "$feature" --project-root "$project" --worktree-path "$feature" --name "test shell" >/dev/null
ctl session create --kind shell --cwd "$HOME" --name "home" >/dev/null
# A project whose last session closed, so the sidebar lists it under Inactive Projects.
mkdir -p "$work/billing-prototype"
ctl session create --kind shell --cwd "$work/billing-prototype" --project-root "$work/billing-prototype" --name "billing" >/dev/null
ctl session close "$(id_of billing)" >/dev/null
sleep 1
ctl session state "$(id_of 'cursor pagination')" waiting >/dev/null
main_id=$(id_of demo-service)
codex_id=$(id_of 'cursor pagination')
printf '%s\n' '{"type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":116000,"output_tokens":12000,"cached_input_tokens":88000},"last_token_usage":{"total_tokens":72000},"model_context_window":200000}}}' > "$work/codex/sessions/$day/rollout-status-preview.jsonl"
printf '%s\n' '{"session_id":"status-preview"}' | ctl session state "$codex_id" waiting --hook-input >/dev/null
ctl session input "$main_id" --text "Make the orders endpoint use cursor pagination" >/dev/null
ctl session select "$main_id" >/dev/null
[[ -n $font_size ]] && ctl appearance set --ui-font-size "$font_size" >/dev/null
# Open the launch dialog on Codex, the agent with the most options.
sqlite3 "$work/state/agtk/preview/agtk.db" \
  "insert or replace into preferences(key, data) values ('quickLaunch', '{\"kind\":\"codex\",\"cwd\":\"$project\",\"projectRoot\":\"$project\",\"worktreePath\":\"$project\"}')"
sleep 1

capture() {
  local name=$1 path
  path=$(ctl ui capture | grep -o '"path":"[^"]*"' | cut -d'"' -f4)
  cp "$path" "$out/$name.png"
  echo "$out/$name.png"
}

# The Queue view with asks, results to read and work, and the panel of one ask.
show_asks() {
  local name id
  for name in "Release manager" "Contract" "Import job" "Old report" "Cost overview"; do
    ctl session create --kind claude --cwd "$project" --project-root "$project" --name "$name" >/dev/null
  done
  for name in "Release manager" "Contract"; do
    ctl session state "$(id_of "$name")" busy >/dev/null
  done
  id=$(id_of "Release manager")
  ctl session ask "$id" --json '{"title":"May the five PRs open, without auto-complete?",
    "about":"Five finished parts of the move to the new pipeline. Two can open **now**:\n\n- the change to the deals key, with its jobs\n- writing the schedules of a day again\n\nThe pool deals, the reserve capacity and the day-ahead prices follow as PR slots come free. All tests pass; nothing has run on ACC yet.",
    "advice":"Yes, in this order. The orders PR has to merge before the one for the capacity, because they touch the same file.",
    "suggestedAnswers":[{"text":"Yes, all five","result":"The first two open right away, the others when a slot comes free.","isAdvised":true},{"text":"Only the first two","result":"The other three wait on their branches until you say so."},{"text":"None yet"}],
    "links":[{"label":"PR 4217","url":"https://dev.azure.com/org/project/_git/demo-service/pullrequest/4217"},{"label":"Release notes","url":"/tmp/notes.md"}],
    "tickets":["2417","2418"]}' >/dev/null
  ctl session ask "$id" --json '{"title":"Did the message to the data team go out yesterday?","about":"One date in it is wrong. If it went out I write a correction."}' >/dev/null
  ctl session ask "$(id_of Contract)" --json '{"title":"Send version 4 of the contract","about":"The PDF does not match the mail that came with it."}' >/dev/null
  ctl session state "$id" ready >/dev/null
  ctl session state "$(id_of Contract)" ready >/dev/null
  ctl session state "$(id_of 'Import job')" busy >/dev/null
  ctl session state "$(id_of 'Old report')" idle >/dev/null
  ctl session state "$(id_of 'Cost overview')" busy >/dev/null
  ctl session state "$(id_of 'Cost overview')" ready >/dev/null
  printf '%s\n' '{"session_id":"reader-preview-1"}' | ctl session state "$main_id" ready --hook-input >/dev/null
  ctl session select "$id" >/dev/null
  sleep 6
}

for surface in "${surfaces[@]}"; do
  if [[ $surface == status ]]; then
    ctl session select "$codex_id" >/dev/null
    sleep 2.5
    capture status
    continue
  fi
  if [[ $surface == main ]]; then
    capture main
    continue
  fi
  # Restart the UI so only one dialog is open; session hosts survive it.
  kill "$ui_pid"; wait "$ui_pid" 2>/dev/null || true
  if [[ $surface == asks ]]; then
    sqlite3 "$work/state/agtk/preview/agtk.db" \
      "insert or replace into preferences(key, data) values ('sidebarQueueView', 'true'), ('readerView', 'true')"
  fi
  if [[ $surface == phone ]]; then
    sqlite3 "$work/state/agtk/preview/agtk.db" \
      "insert or replace into preferences(key, data) values ('phoneAccess', 'true')"
  fi
  start_ui
  ctl session select "$main_id" >/dev/null
  if [[ $surface == changes || $surface == files ]]; then
    ctl session select "$(id_of 'cursor pagination')" >/dev/null
  fi
  if [[ $surface == close-session ]]; then
    # The prompt only opens for the last session in a worktree.
    ctl session close "$(id_of 'test shell')" >/dev/null
    ctl session select "$(id_of 'cursor pagination')" >/dev/null
  fi
  if [[ $surface == brief ]]; then
    ctl brief post --json '{"items":[
      {"id":"next","section":"Next action","text":"Reply to Sanne about the cursor pagination rollout"},
      {"id":"cal:standup","section":"Today","text":"09:30 Stand-up"},
      {"id":"cal:review","section":"Today","text":"14:00 Sprint review"},
      {"id":"ado-pr:2417","section":"Waiting on you","text":"Review PR 2417: Implement cursor pagination","timestamp":"2026-09-22T10:00:00Z","link":"https://dev.azure.com/example/demo/_git/demo-service/pullrequest/2417"},
      {"id":"gmail:1","section":"Waiting on you","text":"Invoice from the landlord needs an answer","timestamp":"2026-09-22T16:40","link":"https://mail.google.com/mail/u/0/#inbox/1"},
      {"id":"todoist:7","section":"Tasks","text":"Renew passport","timestamp":"2026-10-01"}]}' >/dev/null
    ctl brief >/dev/null
  fi
  if [[ $surface == reader ]]; then
    printf '%s\n' '{"session_id":"reader-preview-1"}' | ctl session state "$main_id" ready --hook-input >/dev/null
  fi
  if [[ $surface == asks ]]; then
    show_asks
    capture asks
    continue
  fi
  if [[ $surface == focus ]]; then
    # The banner over the session list, then the dialog over it.
    ctl focus enter "$main_id" "$(id_of 'cursor pagination')" >/dev/null
    sleep 1
    capture focus-mode
  fi
  # The prompt under the session name only lives as long as one UI process.
  ctl session input "$main_id" --text "Make the orders endpoint use cursor pagination" >/dev/null
  shown=$(ctl ui show "$surface" | grep -o '"shown":[a-z]*' | cut -d: -f2)
  [[ $shown == true ]] || { echo "$surface: not available" >&2; continue; }
  if [[ $surface == changes ]]; then
    changes_session=$(id_of 'cursor pagination')
    ctl ui diff "$changes_session" --scope committed --path src/orders.py >/dev/null
    rendered=0
    for _ in $(seq 40); do
      if ctl ui inspect | grep -q '"label":"rendered:'; then
        rendered=1
        break
      fi
      sleep 0.1
    done
    ((rendered)) || { echo "Changes diff did not render" >&2; exit 1; }
  fi
  if [[ $surface == files ]]; then
    files_session=$(id_of 'cursor pagination')
    ctl ui file "$files_session" --path src/orders.py --line 2 --column 5 >/dev/null
    rendered=0
    for _ in $(seq 40); do
      if ctl ui inspect | grep -q '"label":"rendered:'; then
        rendered=1
        break
      fi
      sleep 0.1
    done
    ((rendered)) || { echo "File did not render" >&2; exit 1; }
  fi
  sleep 1.5
  capture "$surface"
  # Focus mode outlives a UI restart, so leave it before the next surface.
  [[ $surface == focus ]] && ctl focus exit >/dev/null
done
pids+=("$ui_pid")

if ((keep)); then
  echo "Instance still running. Drive it with:"
  echo "  AGTK_RUNTIME_ROOT=$runtime $bin/agtkctl --instance preview state"
  echo "Stop it with: kill ${pids[*]}; kill -- -$compositor"
fi
