#!/usr/bin/env bash
# Step 7 acceptance checks on macOS. Uses the release bundle:
#   pnpm -C apps/desktop tauri build --bundles app
#
#   acceptance.sh idle          3 shell sessions in a throwaway HOME; CPU and memory with
#                               the window in front, in the background and hidden.
#   acceptance.sh baseline      The app with no sessions, in front (what WebKit costs alone).
#   acceptance.sh measure PID   Read-only: CPU and memory of a running AgentCode (and its
#                               WebKit processes) over 2 minutes. Sends nothing to it.
#   acceptance.sh burst         CPU seconds while one session prints 2M lines (render cost).
#   acceptance.sh net           The same session flow inside a sandbox that SIGKILLs any
#                               process opening a network connection; the app must survive.
#
# idle and net drive the app with System Events keystrokes (Accessibility permission for
# whatever runs this script) and check AgentCode is frontmost before every key.
# Pass levels: memory < 150 MB (app + WebKit, CLIs excluded); CPU < 0.5% average, or < 2.5% in
# front, where WebKit animates the focused terminal's caret.
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/../../.." && pwd)
APP="$ROOT/target/release/bundle/macos/AgentCode.app/Contents/MacOS/agentcode"
SECS=${SECS:-120}
PID=''

# --- measuring -------------------------------------------------------------------------

secs_of() { # ps TIME/ETIME ([[dd-]hh:]mm:ss[.cc]) -> seconds
  awk -v t="$1" 'BEGIN { d = 0; if (index(t, "-")) { split(t, a, "-"); d = a[1]; t = a[2] }
    n = split(t, p, ":"); s = 0; for (i = 1; i <= n; i++) s = s * 60 + p[i]; print d * 86400 + s }'
}

# WebKit processes started within 60 s of the app: its Web Content, Networking and GPU.
webkit_of() {
  local app_age age pid
  app_age=$(secs_of "$(ps -o etime= -p "$1" | tr -d ' ')")
  ps -A -o pid=,etime=,comm= | awk '/com\.apple\.WebKit\./ { print $1, $2 }' | while read -r pid age; do
    age=$(secs_of "$age")
    # etime has whole seconds, so allow 2 s of rounding either way.
    if awk -v a="$app_age" -v w="$age" 'BEGIN { exit !(w <= a + 2 && a - w <= 60) }'; then echo "$pid"; fi
  done
}

cpu_total() { local t=0 p; for p in "$@"; do t=$(awk -v a="$t" -v b="$(secs_of "$(ps -o time= -p "$p" | tr -d ' ')")" 'BEGIN { print a + b }'); done; echo "$t"; }
footprint_mb() { # summed phys_footprint, one process at a time
  local p; for p in "$@"; do footprint "$p" 2>/dev/null | grep -m1 'Footprint:'; done |
    awk '{ v = $(NF-5); u = $(NF-4); t += (u == "MB" ? v : u == "GB" ? v * 1024 : v / 1024) } END { printf "%.0f", t }'
}

measure() { # label pid
  local pids c0 c1 cpu mem verdict
  # shellcheck disable=SC2207 # PIDs: plain words (bash 3.2 has no mapfile)
  pids=("$2" $(webkit_of "$2"))
  local p each0=() each1=()
  for p in "${pids[@]}"; do each0+=("$(cpu_total "$p")"); done
  c0=$(cpu_total "${pids[@]}"); sleep "$SECS"; c1=$(cpu_total "${pids[@]}")
  for p in "${pids[@]}"; do each1+=("$(cpu_total "$p")"); done
  cpu=$(awk -v a="$c0" -v b="$c1" -v s="$SECS" 'BEGIN { printf "%.2f", (b - a) / s * 100 }')
  mem=$(footprint_mb "${pids[@]}")
  local max=0.5; [ "$1" = front ] && max=2.5
  verdict=$(awk -v c="$cpu" -v m="$mem" -v x="$max" 'BEGIN { print (c < x && m < 150) ? "pass" : "FAIL" }')
  printf '%-12s CPU %5s%%  memory %4s MB  (%d processes)  %s\n' "$1" "$cpu" "$mem" "${#pids[@]}" "$verdict"
  if [ -n "${VERBOSE:-}" ]; then
    local i; for i in "${!pids[@]}"; do
      p=${pids[$i]}
      printf '    %-7s %-30s CPU %5s%%  %4s MB\n' "$p" "$(ps -o comm= -p "$p" | sed 's|.*/||')" \
        "$(awk -v a="${each0[$i]}" -v b="${each1[$i]}" -v s="$SECS" 'BEGIN { printf "%.2f", (b - a) / s * 100 }')" "$(footprint_mb "$p")"
    done
  fi
}

# --- driving the demo app --------------------------------------------------------------

front_pid() { osascript -e 'tell application "System Events" to unix id of first process whose frontmost is true'; }
key() { # System Events key action, only while our demo app is frontmost
  osascript -e "tell application \"System Events\" to set frontmost of (first process whose unix id is $PID) to true" >/dev/null
  sleep 0.3
  [ "$(front_pid)" = "$PID" ] || { echo "abort: AgentCode is not frontmost" >&2; exit 1; }
  osascript -e "tell application \"System Events\" to $1"
}

launch() { # [sandbox profile]
  local run=(env -i "HOME=$DEMO" USER=demo LOGNAME=demo SHELL=/bin/zsh "TMPDIR=$TMPDIR" LANG=en_US.UTF-8 PATH=/usr/bin:/bin)
  [ -n "${1:-}" ] && run=(sandbox-exec -p "$1" "${run[@]}")
  (cd "$DEMO" && exec "${run[@]}" "$APP" </dev/null >"$DEMO/app.log" 2>&1) &
  PID=$!
  sleep 3
}

demo_home() {
  DEMO=$(mktemp -d /tmp/agentcode-acceptance.XXXXXX)
  mkdir -p "$DEMO/project"
  printf "PROMPT='%%1~ \$ '\nunsetopt BEEP\n" >"$DEMO/.zshrc"
  touch "$DEMO/.zprofile" "$DEMO/.hushlogin"
  trap 'kill "$PID" 2>/dev/null; sleep 1; rm -rf "$DEMO"' EXIT
  # First launch creates the database; add the project, then start for real.
  launch "${1:-}"; kill "$PID"; wait "$PID" 2>/dev/null || true
  sqlite3 "$DEMO/Library/Application Support/dev.agentcode.desktop/agentcode.db" \
    "INSERT INTO projects (path, name, created_at) VALUES ('$DEMO/project', 'project', 0);"
  launch "${1:-}"
  key 'tell (first process whose frontmost is true) to set size of window 1 to {1280, 780}'
}

new_shell() { key 'keystroke "t" using command down'; sleep 1; key 'keystroke return'; sleep 0.6; key 'keystroke "s"'; sleep 0.4; key 'keystroke return'; sleep 2; }

sessions() { # N shell sessions (default 3): the last two in a split, the rest hidden
  local n=${N:-3} i
  for ((i = 1; i < n; i++)); do new_shell; done
  if [ "$n" -ge 2 ]; then key 'keystroke "d" using command down'; sleep 1; fi
  new_shell
}

alive() { kill -0 "$PID" 2>/dev/null; }

# --- modes -----------------------------------------------------------------------------

case "${1:-}" in
  measure)
    PID=${2:?usage: acceptance.sh measure PID}
    echo "Measuring PID $PID and its WebKit processes for ${SECS}s (read-only)."
    measure running "$PID"
    ;;
  idle)
    demo_home
    sessions
    sleep "${SETTLE:-30}" # let shells and the first paint settle
    echo "${N:-3} idle shell sessions; ${SECS}s per state."
    measure front "$PID"
    [ "${STATES:-all}" = front ] && exit 0
    osascript -e 'tell application "Finder" to activate'; sleep "${SETTLE:-30}"
    measure background "$PID"
    osascript -e "tell application \"System Events\" to set visible of (first process whose unix id is $PID) to false"; sleep "${SETTLE:-30}"
    measure hidden "$PID"
    ;;
  burst)
    # Rendering cost under heavy output: CPU seconds spent while one session prints 2M lines.
    N=1 demo_home
    N=1 sessions; sleep 5
    # shellcheck disable=SC2207 # PIDs: plain words
    pids=("$PID" $(webkit_of "$PID")); c0=$(cpu_total "${pids[@]}")
    key 'keystroke "seq 1 2000000"'; key 'keystroke return'
    sleep "$SECS"
    c1=$(cpu_total "${pids[@]}")
    awk -v a="$c0" -v b="$c1" -v s="$SECS" 'BEGIN { printf "burst: %.1f CPU seconds in %ds (app + WebKit)\n", b - a, s }'
    ;;
  baseline)
    demo_home
    sleep "${SETTLE:-30}"
    echo "No sessions (the bare app); ${SECS}s in front."
    measure baseline "$PID"
    ;;
  net)
    demo_home '(version 1)(allow default)(deny network-outbound (remote ip) (with send-signal SIGKILL))'
    sessions
    key 'keystroke "\\" using command down'; sleep 2     # Changes panel
    key 'keystroke "g" using command down'; sleep 1      # keyboard review
    key 'key code 53'; sleep 0.5                         # back to the terminal
    key 'keystroke "echo hello > note.txt"'; key 'keystroke return'; sleep 2
    key "tell (first process whose unix id is $PID) to click menu item \"Getting Started\" of menu \"Help\" of menu bar 1"; sleep 1
    key 'key code 53'; sleep 1
    if alive; then echo "net: pass (app ran the flow under a kill-on-network sandbox)"; else echo "net: FAIL (app was killed: it opened a network connection)"; exit 1; fi
    ;;
  *) sed -n '2,15p' "$0"; exit 2 ;;
esac
