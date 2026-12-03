#!/usr/bin/env bash
# Native keybinding checklist. Sends real keystrokes to the running AgentCode
# window and checks the exact bytes that reach the PTY. Whatever arrives here
# is what claude/codex read, since the PTY passes bytes through unchanged.
#
# Needs: AgentCode running with the "shell" tab focused, and Accessibility
# permission for the app running this script (System Settings > Privacy &
# Security > Accessibility). Overwrites the clipboard for the paste check and
# restores its text afterwards.
#
# KITTY=1 runs the same keys with the kitty keyboard protocol on (flag 1,
# "disambiguate", which claude/codex push): checks use the 4th column when set.
# Before every key it checks AgentCode is still frontmost and aborts otherwise,
# so a focus change never sends Ctrl+C or a paste to another app.
#
# Not covered here: Option-composed characters and dead keys (Option+B -> ∫,
# Option+E E -> é). They go through the macOS text input system, which synthetic
# System Events keystrokes don't drive faithfully. Check them by hand.
set -euo pipefail

dir=$(mktemp -d)
saved_clip=$(pbpaste 2>/dev/null || true)
trap 'printf %s "$saved_clip" | pbcopy; rm -rf "$dir"' EXIT

# Raw-mode capture with bracketed paste on. Keys are separated by "|"; "END" stops it.
cat >"$dir/cap.pl" <<'PERL'
$| = 1;
system("stty raw -echo");
print "\e[?2004h";
print "\e[>1u" if $ENV{KITTY};
my $buf = "";
while (sysread(STDIN, my $c, 1)) { $buf .= $c; last if $buf =~ /END$/; }
print "\e[<u" if $ENV{KITTY};
print "\e[?2004l";
system("stty sane");
$buf =~ s/END$//;
open(my $f, ">", $ARGV[0]) or die "$!";
print $f join("\n", map { unpack("H*", $_) } split(/\|/, $buf, -1)), "\n";
close $f;
PERL

# name | AppleScript (inside System Events) | expected hex ("" = must not reach the PTY) | expected hex with KITTY=1 (if different)
checks=(
  'Ctrl+B (background)|keystroke "b" using control down|02|1b5b39383b3575'
  'Ctrl+C (interrupt)|keystroke "c" using control down|03|1b5b39393b3575'
  'Ctrl+R (history)|keystroke "r" using control down|12|1b5b3131343b3575'
  'Ctrl+D|keystroke "d" using control down|04|1b5b3130303b3575'
  'Ctrl+Z|keystroke "z" using control down|1a|1b5b3132323b3575'
  'Ctrl+A|keystroke "a" using control down|01|1b5b39373b3575'
  'Esc (interrupt)|key code 53|1b|1b5b323775'
  'Esc Esc (rewind)|key code 53\ndelay 0.05\nkey code 53|1b1b|1b5b3237751b5b323775'
  'Shift+Tab (mode cycle)|key code 48 using shift down|1b5b5a|1b5b393b3275'
  'Tab|key code 48|09'
  'Option+Enter (newline)|key code 36 using option down|1b0d|1b5b31333b3375'
  'Shift+Enter (newline)|key code 36 using shift down|0d|1b5b31333b3275'
  'Backspace|key code 51|7f'
  'Up arrow|key code 126|1b5b41'
  '! (bash mode)|keystroke "!"|21'
  '@ (mention)|keystroke "@"|40'
  'Cmd+V (bracketed paste)|keystroke "v" using command down|1b5b3230307e68690d74686572651b5b3230317e'
  'Cmd+C, no selection|keystroke "c" using command down|'
  'Cmd+K (app shortcut)|keystroke "k" using command down|'
)

printf 'hi\nthere' | pbcopy

guard='set f to name of first process whose frontmost is true
  if f is not "agentcode" then error "focus left AgentCode, aborted"'
keys=""
for c in "${checks[@]}"; do
  IFS='|' read -r _ script _ <<<"$c"
  keys+="$guard"$'\n'"$(printf '%b' "$script")"$'\n''delay 0.15'$'\n'"$guard"$'\n''keystroke "|"'$'\n''delay 0.15'$'\n'
done

osascript <<OSA
tell application "AgentCode" to activate
delay 0.5
tell application "System Events"
  $guard
  keystroke "${KITTY:+KITTY=1 }perl $dir/cap.pl $dir/keys.hex"
  key code 36
  delay 1
$keys
  $guard
  keystroke "END"
end tell
OSA

for _ in {1..50}; do [[ -s "$dir/keys.hex" ]] && break; sleep 0.1; done
[[ -s "$dir/keys.hex" ]] || { echo "no capture: is the shell tab focused?"; exit 1; }

got=()
while IFS= read -r line; do got+=("$line"); done <"$dir/keys.hex" # bash 3.2: no mapfile
fail=0
for i in "${!checks[@]}"; do
  IFS='|' read -r name _ want kwant <<<"${checks[$i]}"
  [[ -n "${KITTY:-}" && -n "$kwant" ]] && want=$kwant
  have=${got[$i]-<missing>}
  if [[ "$have" == "$want" ]]; then
    printf 'PASS  %-36s %s\n' "$name" "${want:-(nothing)}"
  else
    printf 'FAIL  %-36s want %s, got %s\n' "$name" "${want:-(nothing)}" "${have:-(nothing)}"
    fail=1
  fi
done
exit $fail
