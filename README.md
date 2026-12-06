# AgentCode

A small macOS app for running coding agents side by side. It runs the real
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
- **Worktree per session.** Optionally start a session on a new branch in its own
  worktree under `~/.agentcode/worktrees/<project>/<branch>`. When you delete
  it you choose to keep it, remove the worktree, or remove the worktree and
  branch. AgentCode warns about uncommitted files and commits that exist only
  on that branch before anything is lost.
- **Changes panel.** Every file changed since the session's base commit, with
  unified or split diffs and syntax highlighting. It refreshes from file-system
  events while open and costs nothing when closed.
- **Activity timeline.** Tool calls read from each CLI's own transcript or
  rollout file. AgentCode stores none of it.
- **Status badges.** Running, done and "needs you", from Claude hooks passed per
  session and from Codex's own notifications. Your global CLI settings are never
  touched.
- **Several accounts.** Pick which `~/.claude*` or `~/.codex*` config folder new
  sessions use.

![Changes panel next to a shell session](docs/media/changes.png)

<img src="docs/media/delete-choice.png" width="480" alt="Delete choice for a worktree session">

## Trust

- The app makes no network calls. Only the CLIs (and git, when you push) do.
- No telemetry, no update checks, no remote fonts. The webview runs under a
  strict CSP.
- It never edits `~/.claude/settings.json` or `~/.codex/config.toml`. Hooks and
  flags are passed per session.
- Permission-bypass flags are only used for sessions where you turned them on.
- It only signals processes it started. No process scanning.
- Delete means delete: rows are removed and the database is vacuumed.

## Shortcuts

| Keys | Action |
| --- | --- |
| `⌘T` | New session |
| `⌘O` | Add project |
| `⌘W` | Close session |
| `⌘D` / `⇧⌘D` | Split right / down |
| `⌘1`–`⌘9` | Jump to session |
| `⌘\` | Changes and Activity panel |

## Build

Requirements: macOS, Xcode Command Line Tools, stable Rust, Node 22+ and pnpm
(`corepack enable`). Install `claude` and/or `codex` separately.

```sh
pnpm install        # also points git at .githooks for commit linting
pnpm dev            # run in development
pnpm build          # release .app in target/release/bundle/macos
pnpm check          # clippy, cargo tests, vue-tsc, eslint, frontend tests
```

There are no signed releases yet; build from source.

## Status

Early and personal. Projects, sessions, splits, the observer, worktrees, diffs
and activity work today. Commit, push and PR from the app, settings, and
packaging are next.

## Contributing

Commits follow [Conventional Commits](https://www.conventionalcommits.org)
(`feat: …`, `fix: …`, `docs: …`), checked by commitlint in a `commit-msg` hook.

## License

[MIT](LICENSE)
