# AgentCode

A small desktop app (macOS and Linux) for running coding agents side by side. It runs the real
[Claude Code](https://docs.anthropic.com/en/docs/claude-code) and
[Codex](https://github.com/openai/codex) CLIs in terminal panes, so every
keybinding, slash command and permission prompt works exactly as it does in
your terminal. AgentCode adds projects, a git worktree per session, a live
diff panel and status badges around them.

![New worktree session, a change, and the live diff](docs/media/worktree-flow.gif)

## Features

- **The real CLIs.** `claude`, `codex` or your login shell, each in its own PTY.
  Nothing is re-implemented or wrapped.
- **Projects and sessions.** A sidebar of folders and their sessions. Split panes,
  `⌘1`–`⌘9` to jump, and hidden sessions buffer output instead of rendering.
- **Worktree per session.** Optionally start a Claude or Codex session on a new
  branch in its own worktree under `~/.agentcode/worktrees/<project>/<branch>`.
  Shells start in the project folder. When you delete
  it you choose to keep it, remove the worktree, or remove the worktree and
  branch. AgentCode warns about uncommitted files and commits that exist only
  on that branch before anything is lost.
- **Changes panel.** Every file changed since the session's base commit, with
  unified or split diffs and syntax highlighting. It refreshes from file-system
  events while open and costs nothing when closed.
- **Commit, push, pull request.** Check the files to commit, write the message,
  commit. Push or publish the branch, then open its pull request through `gh`
  (or GitHub's compare page). Your own git hooks and credentials apply.
- **Activity timeline.** Tool calls read from each CLI's own transcript or
  rollout file. AgentCode stores none of it.
- **Status badges.** Running, done and "needs you", from Claude hooks passed per
  session and from Codex's own notifications. Your global CLI settings are never
  touched.
- **Work and personal accounts.** Pick which `~/.claude*` or `~/.codex*` config
  folder new sessions use, for example to keep a work account apart from a
  personal one. Use it for that, not to rotate accounts past usage limits:
  that breaks Anthropic's and OpenAI's terms.

![Changes panel next to a shell session](docs/media/changes.png)

<p>
  <img src="docs/media/commit.png" width="300" alt="Commit box with one file left unchecked">
  <img src="docs/media/delete-choice.png" width="420" alt="Delete choice for a worktree session">
</p>

## Trust

- The app makes no network calls. Only the CLIs do, plus git, gh and your
  browser when you push or open a pull request.
- No telemetry, no update checks, no remote fonts. The webview runs under a
  strict CSP.
- It never edits `~/.claude/settings.json` or `~/.codex/config.toml`. Hooks and
  flags are passed per session.
- Permission-bypass flags are only used for sessions where you turned them on.
- It only signals processes it started. No process scanning.
- Closing a session, quitting or a crash ends everything the session started,
  including servers an agent left running. Jobs you detach in a shell with
  `nohup` or `disown` keep running, as they would after closing a terminal.
- Delete means delete: rows are removed and the database is vacuumed.

## Getting started

1. **Add a project:** `+ Add`, drop a folder on the sidebar, or `⌘O`.
2. **Start a session:** `⌘T`, pick the project, then Claude, Codex or a shell.
   In a git repo you can give it its own branch and worktree.
3. **Review and ship:** `⌘\` opens Changes; `⌘G` also moves the keyboard into
   it. `↑`/`↓` pick a file, `Space` includes or excludes it, `PgUp`/`PgDn`
   scroll the diff, `Tab` reaches the message box, `⌘Enter` commits and `Esc`
   returns to the terminal. Then push and open the pull request.

The app shows these steps until your first session. Help → Getting Started
brings them back.

## Shortcuts

| macOS | Linux | Action |
| --- | --- | --- |
| `⌘T` | `Ctrl+Shift+T` | New session |
| `⌘O` | `Ctrl+Shift+O` | Add project |
| `⌘W` | `Ctrl+Shift+W` | Close session |
| `⌘D` / `⇧⌘D` | `Ctrl+Shift+D` / `Ctrl+Shift+E` | Split right / down |
| `⌘1`–`⌘9` | `Alt+1`–`Alt+9` | Jump to session |
| `⌘\` | `Ctrl+Shift+\` | Changes and Activity panel |
| `⌘K` | `Ctrl+Shift+K` | Command palette: jump to a session or run any action |
| `⌘G` | `Ctrl+Shift+G` | Review changes by keyboard |
| `⌘,` | `Ctrl+Shift+,` | Settings: theme, Option as Meta, default agent, database size and clear |
| `⌘C` / `⌘V` | `Ctrl+Shift+C` / `Ctrl+Shift+V` | Copy / paste |

On Linux, plain `Ctrl` keys always go to the terminal, so `Ctrl+C`, `Ctrl+D` and
`Ctrl+W` keep working in the CLIs.

## Install

Download from [Releases](https://github.com/rannieo/agentcode/releases/latest).
Install `claude` and/or `codex` separately.

- **macOS** (Apple silicon and Intel): open the `.dmg` and drag AgentCode to
  Applications. Builds aren't signed yet, so macOS blocks the first launch.
  Allow it once in System Settings → Privacy & Security → Open Anyway, or run
  `xattr -dr com.apple.quarantine /Applications/AgentCode.app`.
- **Linux** (x86_64 and arm64): the AppImage (`chmod +x`, then run it) or the
  `.deb` (`sudo apt install ./AgentCode_*.deb`). Needs WebKitGTK 4.1, which
  current Ubuntu, Debian and Fedora releases ship.

## Build

Requirements: stable Rust, Node 22+ and pnpm (`corepack enable`). On macOS, the
Xcode Command Line Tools. On Linux, the WebKitGTK and GTK development packages
(Debian/Ubuntu: `libwebkit2gtk-4.1-dev libgtk-3-dev librsvg2-dev libxdo-dev build-essential`).

```sh
pnpm install        # also points git at .githooks for commit linting
pnpm dev            # run in development
pnpm build          # release bundle in target/release/bundle
pnpm check          # clippy, cargo tests, vue-tsc, eslint, frontend tests
```

## Status

Early (v0.x). Projects, sessions, splits, status badges, worktrees, diffs,
activity, commit/push/PR, a command palette, settings and light/dark themes work
today. Next: code signing for macOS (1.0). Windows comes later.

Measured on an M-series Mac with three idle shell sessions (app plus its WebKit
processes): about 90 MB of memory; CPU near 0% in the background or hidden and
1-2.5% in front with a terminal focused, from WebKit's text-cursor animation.
Run `apps/desktop/scripts/acceptance.sh` to check your own machine.

## Contributing

Commits follow [Conventional Commits](https://www.conventionalcommits.org)
(`feat: …`, `fix: …`, `docs: …`), checked by commitlint in a `commit-msg` hook.

`apps/desktop/scripts/keycheck.sh` is a macOS keybinding check: with AgentCode
running a shell session in front, it sends real keys and compares the bytes
that reach the terminal (run it after touching keyboard handling; it needs
Accessibility permission).

## License

[MIT](LICENSE)

The bundled JetBrains Mono font is under the [SIL Open Font License
1.1](apps/desktop/src/assets/fonts/OFL.txt).
