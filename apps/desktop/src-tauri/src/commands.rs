//! IPC commands. Thin glue between the UI and the Tauri-free core crates.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::observer::{self, CodexSpec, Observer};
use crate::panel::{Panel, ToolEvent};
use git_ops::{BranchState, FileChange, Git, Losses};
use pty_host::{Alert, PtyHost, SessionId as PtyId, SpawnOpts};
use store::{Agent, NewSession, Project, Session, Store};
use tauri::ipc::{Channel, InvokeResponseBody, IpcResponse};
use tauri::{AppHandle, Manager, State};

/// Raw PTY output. Sent as an ArrayBuffer, never JSON-encoded.
/// An empty buffer is the pty-host reset marker (hidden session overflowed).
#[derive(specta::Type)]
pub struct PtyBytes(pub Vec<u8>);

impl IpcResponse for PtyBytes {
    fn body(self) -> tauri::Result<InvokeResponseBody> {
        Ok(InvokeResponseBody::Raw(self.0))
    }
}

type CmdResult<T> = Result<T, String>;

fn err(e: impl ToString) -> String {
    e.to_string()
}

pub fn user_shell() -> String {
    std::env::var("SHELL").unwrap_or_else(|_| {
        if cfg!(target_os = "macos") {
            "/bin/zsh"
        } else {
            "/bin/bash"
        }
        .into()
    })
}

/// Vars handed to the clean login shell, and passed through if it doesn't export them
/// (git push needs the launchd ssh-agent socket).
const PASSTHROUGH: [&str; 7] = [
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "TMPDIR",
    "SSH_AUTH_SOCK",
    "__CF_USER_TEXT_ENCODING",
];

/// Session markers a parent claude/codex sets for its children. If AgentCode itself was
/// started from an agent session they must not reach ours (claude would run as a child:
/// no transcript, the parent's config dir and messaging socket).
fn is_agent_marker(k: &str) -> bool {
    k.starts_with("CLAUDE") || k.starts_with("CODEX_")
}

/// Every session's environment: what a new terminal window gets (see `pty_host::login_env`).
/// If the shell lookup fails, our own env minus agent markers.
fn session_env_from(
    login: Option<Vec<(String, String)>>,
    inherited: Vec<(String, String)>,
) -> Vec<(String, String)> {
    let pass: Vec<_> = inherited
        .iter()
        .filter(|(k, _)| PASSTHROUGH.contains(&k.as_str()))
        .cloned()
        .collect();
    let mut env = login.unwrap_or_else(|| {
        inherited
            .into_iter()
            .filter(|(k, _)| !is_agent_marker(k))
            .collect()
    });
    for (k, v) in pass {
        if !env.iter().any(|(x, _)| *x == k) {
            env.push((k, v));
        }
    }
    // Finder-launched apps get no LANG; without it zsh/CLIs mangle UTF-8.
    if !env.iter().any(|(k, _)| k == "LANG") {
        env.push(("LANG".into(), "en_US.UTF-8".into()));
    }
    env
}

/// Resolved once per run; warmed at startup so the first spawn rarely waits.
pub fn session_env() -> &'static [(String, String)] {
    static ENV: OnceLock<Vec<(String, String)>> = OnceLock::new();
    ENV.get_or_init(|| {
        let inherited: Vec<_> = std::env::vars().collect();
        let base: Vec<_> = inherited
            .iter()
            .filter(|(k, _)| PASSTHROUGH.contains(&k.as_str()))
            .cloned()
            .collect();
        session_env_from(pty_host::login_env(&user_shell(), &base), inherited)
    })
}

fn home() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| "/".into())
}

/// Random v4 UUID from the kernel CSPRNG (/dev/urandom exists on macOS and Linux).
fn uuid_v4() -> std::io::Result<String> {
    use std::io::Read;
    let mut b = [0u8; 16];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut b)?;
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &h[0..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..]
    ))
}

/// Claude's transcript for this session id, if it has written one. Read-only lookup in the
/// CLI's own data dir; decides `--resume <id>` vs starting fresh with `--session-id <id>`.
fn claude_transcript(config: &Path, id: &str) -> Option<PathBuf> {
    let file = format!("{id}.jsonl");
    std::fs::read_dir(config.join("projects"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path().join(&file))
        .find(|p| p.is_file())
}

/// Where an agent keeps its config, history and login: the default folder under HOME
/// and the env var that points the CLI somewhere else (what a `claude-personal`-style
/// alias sets).
fn config_base(agent: Agent) -> Option<(&'static str, &'static str)> {
    match agent {
        Agent::Claude => Some((".claude", "CLAUDE_CONFIG_DIR")),
        Agent::Codex => Some((".codex", "CODEX_HOME")),
        Agent::Shell => None,
    }
}

/// `.claude` itself, or a sibling such as `.claude_personal` / `.claude-work`.
fn is_config_name(base: &str, name: &str) -> bool {
    name == base
        || name
            .strip_prefix(base)
            .and_then(|rest| rest.strip_prefix('_').or_else(|| rest.strip_prefix('-')))
            .is_some_and(|suffix| !suffix.is_empty() && !suffix.contains('/'))
}

/// Config folders found in HOME for this agent. The default is always offered (the
/// CLI creates it on first run). Read-only: lists names, never opens the folders.
/// Note: only HOME siblings; a CLAUDE_CONFIG_DIR/CODEX_HOME pointing elsewhere isn't offered.
fn config_options(home: &Path, base: &str) -> Vec<String> {
    let mut names = vec![base.to_owned()];
    for entry in std::fs::read_dir(home).into_iter().flatten().flatten() {
        if let Ok(name) = entry.file_name().into_string()
            && name != base
            && is_config_name(base, &name)
            && entry.path().is_dir()
        {
            names.push(name);
        }
    }
    names.sort();
    names
}

fn config_dir(home: &Path, base: &str, name: &str) -> CmdResult<PathBuf> {
    let dir = home.join(name);
    if name == base || (is_config_name(base, name) && dir.is_dir()) {
        Ok(dir)
    } else {
        Err(format!("~/{name} is not available on this Mac."))
    }
}

fn config_key(agent: Agent) -> String {
    format!("config.{}", agent.as_str())
}

/// The app-wide choice for this agent; the CLI's default folder until the user picks one.
fn selected_config(store: &Store, agent: Agent) -> CmdResult<Option<String>> {
    let Some((base, _)) = config_base(agent) else {
        return Ok(None);
    };
    Ok(Some(
        store
            .kv_get(&config_key(agent))
            .map_err(err)?
            .unwrap_or_else(|| base.to_owned()),
    ))
}

/// Program, args and config folder for a session. Behavior flags are only the ones the user
/// chose; the rest is per-session observation.
fn command_for(
    s: &Session,
    resume: bool,
    home: &Path,
    env: &mut Vec<(String, String)>,
) -> CmdResult<(String, Vec<String>, Option<PathBuf>)> {
    let mut args: Vec<String> = Vec::new();
    // Point the CLI at the session's config folder, as the user's own alias would.
    // Sessions from before configs existed keep whatever the login shell sets.
    let config = match (config_base(s.agent), &s.config) {
        (Some((base, var)), Some(name)) => {
            let dir = config_dir(home, base, name)?;
            env.retain(|(key, _)| key != var);
            if name != base {
                env.push((var.into(), dir.to_string_lossy().into_owned()));
            }
            Some(dir)
        }
        (Some((base, var)), None) => Some(
            env.iter()
                .find(|(key, _)| key == var)
                .map(|(_, value)| PathBuf::from(value))
                .unwrap_or_else(|| home.join(base)),
        ),
        (None, _) => None,
    };
    let (program, args) = match s.agent {
        Agent::Shell => (user_shell(), vec!["-l".into()]),
        Agent::Claude => {
            let config = config.as_deref().expect("claude has a config folder");
            // Bypass is always reachable through the CLI's own Shift+Tab cycle; "start in
            // bypass" is the user's per-session choice.
            args.push(if s.bypass {
                "--dangerously-skip-permissions".into()
            } else {
                "--allow-dangerously-skip-permissions".into()
            });
            if let Some(id) = &s.agent_session_id {
                let flag = if claude_transcript(config, id).is_some() {
                    "--resume"
                } else {
                    "--session-id"
                };
                args.extend([flag.into(), id.clone()]);
            }
            args.extend(["--settings".into(), observer::claude_settings()]);
            ("claude".into(), args)
        }
        Agent::Codex => {
            if resume {
                args.push("resume".into());
                // Bound by the observer from the rollout; older sessions get the picker.
                args.extend(s.agent_session_id.clone());
            }
            if s.bypass {
                args.push("--dangerously-bypass-approvals-and-sandbox".into());
            }
            ("codex".into(), args)
        }
    };
    Ok((program, args, config))
}

/// Config folders found for one agent, and the one new sessions use.
#[derive(serde::Serialize, specta::Type)]
pub struct AgentConfig {
    agent: Agent,
    options: Vec<String>,
    selected: String,
}

#[derive(serde::Serialize, specta::Type)]
pub struct AppState {
    projects: Vec<Project>,
    configs: Vec<AgentConfig>,
    sessions: Vec<Session>,
    /// Opaque UI layout JSON, owned by the frontend.
    layout: Option<String>,
    /// Opaque settings JSON, owned by the frontend.
    settings: Option<String>,
}

#[tauri::command]
#[specta::specta]
pub fn state_load(store: State<'_, Store>) -> CmdResult<AppState> {
    Ok(AppState {
        projects: store.projects().map_err(err)?,
        configs: [Agent::Claude, Agent::Codex]
            .into_iter()
            .map(|agent| {
                let (base, _) = config_base(agent).expect("agents have a config base");
                Ok(AgentConfig {
                    agent,
                    options: config_options(&home(), base),
                    selected: selected_config(&store, agent)?.expect("agents have a config"),
                })
            })
            .collect::<CmdResult<_>>()?,
        sessions: store.sessions().map_err(err)?,
        layout: store.kv_get("layout").map_err(err)?,
        settings: store.kv_get("settings").map_err(err)?,
    })
}

#[tauri::command]
#[specta::specta]
pub fn settings_save(store: State<'_, Store>, settings: String) -> CmdResult<()> {
    store.kv_set("settings", &settings).map_err(err)
}

/// Ends every session's processes, then erases the database. Worktrees, branches and the
/// CLIs' transcripts stay on disk.
#[tauri::command(async)]
#[specta::specta]
pub fn db_clear(store: State<'_, Store>, host: State<'_, PtyHost>) -> CmdResult<()> {
    host.close_all(std::time::Duration::from_millis(500));
    store.clear_all().map_err(err)
}

#[derive(serde::Serialize, specta::Type)]
pub struct DbInfo {
    path: String,
    /// The database plus its WAL and shared-memory files.
    bytes: f64,
}

#[tauri::command]
#[specta::specta]
pub fn db_info(app: AppHandle) -> CmdResult<DbInfo> {
    let path = app.path().app_data_dir().map_err(err)?.join("agentcode.db");
    let size = |suffix: &str| {
        let mut p = path.clone().into_os_string();
        p.push(suffix);
        std::fs::metadata(p).map(|m| m.len()).unwrap_or(0)
    };
    Ok(DbInfo {
        bytes: (size("") + size("-wal") + size("-shm")) as f64,
        path: path.display().to_string(),
    })
}

#[tauri::command]
#[specta::specta]
pub fn layout_save(store: State<'_, Store>, layout: String) -> CmdResult<()> {
    store.kv_set("layout", &layout).map_err(err)
}

#[tauri::command]
#[specta::specta]
pub fn project_add(store: State<'_, Store>, path: String) -> CmdResult<Project> {
    let dir = std::fs::canonicalize(&path).map_err(|e| format!("{path}: {e}"))?;
    if !dir.is_dir() {
        return Err(format!("not a folder: {path}"));
    }
    store.add_project(&dir.to_string_lossy()).map_err(err)
}

#[cfg(target_os = "macos")]
/// AppKit's own folder picker (NSOpenPanel), run on the main thread. It is part of
/// our app, so it takes keyboard focus (an osascript dialog belongs to a background
/// process and doesn't). None when the user cancels.
fn pick_folder(app: &AppHandle) -> Option<String> {
    let (tx, rx) = std::sync::mpsc::channel();
    app.run_on_main_thread(move || {
        use objc2_app_kit::{NSModalResponseOK, NSOpenPanel};
        use objc2_foundation::{MainThreadMarker, NSString};
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let panel = NSOpenPanel::openPanel(mtm);
        panel.setCanChooseDirectories(true);
        panel.setCanChooseFiles(false);
        panel.setAllowsMultipleSelection(false);
        panel.setMessage(Some(&NSString::from_str("Add project")));
        let ok = panel.runModal() == NSModalResponseOK;
        let path = if ok {
            panel.URL().and_then(|u| u.path()).map(|p| p.to_string())
        } else {
            None
        };
        let _ = tx.send(path);
    })
    .ok()?;
    rx.recv().ok().flatten()
}

/// GTK's own folder chooser, run on the main thread. None when the user cancels.
#[cfg(target_os = "linux")]
fn pick_folder(app: &AppHandle) -> Option<String> {
    let (tx, rx) = std::sync::mpsc::channel();
    let window = app.get_webview_window("main");
    app.run_on_main_thread(move || {
        use gtk::prelude::*;
        // GTK objects aren't Send: look the parent up on the main thread.
        let parent = window.and_then(|w| w.gtk_window().ok());
        let dialog = gtk::FileChooserDialog::with_buttons(
            Some("Add project"),
            parent.as_ref(),
            gtk::FileChooserAction::SelectFolder,
            &[
                ("Cancel", gtk::ResponseType::Cancel),
                ("Add", gtk::ResponseType::Accept),
            ],
        );
        let path = (dialog.run() == gtk::ResponseType::Accept)
            .then(|| dialog.filename())
            .flatten()
            .map(|p| p.to_string_lossy().into_owned());
        dialog.close();
        let _ = tx.send(path);
    })
    .ok()?;
    rx.recv().ok().flatten()
}

/// Linux Ctrl+Shift+C (macOS copies through the system Edit menu).
#[tauri::command(async)]
#[specta::specta]
pub fn clipboard_write(app: AppHandle, text: String) -> CmdResult<()> {
    #[cfg(target_os = "linux")]
    return app
        .run_on_main_thread(move || {
            let c = gtk::Clipboard::get(&gtk::gdk::SELECTION_CLIPBOARD);
            c.set_text(&text);
            c.store();
        })
        .map_err(err);
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (app, text);
        Err("Copy from the Edit menu.".into())
    }
}

/// Linux Ctrl+Shift+V: the clipboard's text, empty if it holds none.
#[tauri::command(async)]
#[specta::specta]
pub fn clipboard_read(app: AppHandle) -> CmdResult<String> {
    #[cfg(target_os = "linux")]
    {
        let (tx, rx) = std::sync::mpsc::channel();
        app.run_on_main_thread(move || {
            let c = gtk::Clipboard::get(&gtk::gdk::SELECTION_CLIPBOARD);
            let _ = tx.send(c.wait_for_text().map(|t| t.to_string()).unwrap_or_default());
        })
        .map_err(err)?;
        rx.recv().map_err(err)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = app;
        Err("Paste from the Edit menu.".into())
    }
}

#[tauri::command(async)]
#[specta::specta]
pub fn project_pick(app: AppHandle, store: State<'_, Store>) -> CmdResult<Option<Project>> {
    match pick_folder(&app) {
        Some(path) => project_add(store, path).map(Some),
        None => Ok(None),
    }
}

/// Choose the config folder new sessions of this agent use (existing sessions keep theirs).
#[tauri::command]
#[specta::specta]
pub fn config_set(store: State<'_, Store>, agent: Agent, name: String) -> CmdResult<()> {
    let (base, _) = config_base(agent).ok_or("shell sessions have no config")?;
    config_dir(&home(), base, &name)?;
    store.kv_set(&config_key(agent), &name).map_err(err)
}

/// Where AgentCode puts session worktrees: outside every repo, no spaces in the path.
fn worktree_root() -> PathBuf {
    home().join(".agentcode/worktrees")
}

fn worktree_path(project: &Project, branch: &str) -> PathBuf {
    worktree_root().join(&project.name).join(branch)
}

fn project_of(store: &Store, id: u32) -> CmdResult<Project> {
    store
        .projects()
        .map_err(err)?
        .into_iter()
        .find(|p| p.id == id)
        .ok_or_else(|| "unknown project".into())
}

/// Offer "new worktree" only in git repos. Looks for `.git` the way git does; no process.
#[tauri::command]
#[specta::specta]
pub fn project_is_repo(store: State<'_, Store>, project_id: u32) -> CmdResult<bool> {
    let p = project_of(&store, project_id)?;
    Ok(Path::new(&p.path)
        .ancestors()
        .any(|a| a.join(".git").exists()))
}

/// What to remove along with a session that has its own worktree. Keep is the default.
#[derive(Clone, Copy, PartialEq, Eq, serde::Deserialize, specta::Type)]
#[serde(rename_all = "lowercase")]
pub enum Cleanup {
    Keep,
    Worktree,
    Both,
}

/// Removes a session's worktree (and branch) as chosen. Refuses to lose work the user
/// hasn't confirmed (`force`), whatever the UI showed.
fn cleanup_worktree(
    s: &Session,
    project: &Project,
    cleanup: Cleanup,
    force: bool,
) -> CmdResult<()> {
    let Some(branch) = s.branch.as_deref().filter(|_| cleanup != Cleanup::Keep) else {
        return Ok(());
    };
    let git = Git::new(session_env());
    let repo = Path::new(&project.path);
    let wt = worktree_path(project, branch);
    let losses = git.losses(repo, &wt, branch)?;
    let at_risk = losses.uncommitted > 0 || (cleanup == Cleanup::Both && losses.unmerged > 0);
    if at_risk && !force {
        return Err(format!(
            "{}: this would lose work. Confirm to delete anyway.",
            s.title
        ));
    }
    git.remove_worktree(repo, &wt, force)?;
    // Folders left empty by a branch name with slashes, up to (not including) the root.
    let root = worktree_root();
    for dir in wt.ancestors().skip(1).take_while(|d| *d != root) {
        if std::fs::remove_dir(dir).is_err() {
            break;
        }
    }
    if cleanup == Cleanup::Both {
        // Nothing exists only on this branch (checked above) or the user confirmed: `-D`,
        // since git's `-d` asks a different question (merged into the current HEAD?).
        git.delete_branch(repo, branch, true)?;
    }
    Ok(())
}

fn sum_losses(project: &Project, sessions: &[Session]) -> CmdResult<Losses> {
    let git = Git::new(session_env());
    let mut total = Losses::default();
    for s in sessions {
        if let Some(branch) = &s.branch {
            let l = git.losses(
                Path::new(&project.path),
                &worktree_path(project, branch),
                branch,
            )?;
            total.uncommitted += l.uncommitted;
            total.unmerged += l.unmerged;
        }
    }
    Ok(total)
}

/// What deleting this session's worktree and branch would lose (zeros without a worktree).
#[tauri::command(async)]
#[specta::specta]
pub fn session_losses(store: State<'_, Store>, id: u32) -> CmdResult<Losses> {
    let s = store.session(id).map_err(err)?;
    sum_losses(&project_of(&store, s.project_id)?, &[s])
}

/// The same, summed over a project's sessions.
#[tauri::command(async)]
#[specta::specta]
pub fn project_losses(store: State<'_, Store>, id: u32) -> CmdResult<Losses> {
    let project = project_of(&store, id)?;
    let sessions: Vec<_> = store
        .sessions()
        .map_err(err)?
        .into_iter()
        .filter(|s| s.project_id == id)
        .collect();
    sum_losses(&project, &sessions)
}

#[tauri::command(async)]
#[specta::specta]
pub fn project_delete(
    store: State<'_, Store>,
    id: u32,
    cleanup: Cleanup,
    force: bool,
) -> CmdResult<()> {
    let project = project_of(&store, id)?;
    for s in store
        .sessions()
        .map_err(err)?
        .iter()
        .filter(|s| s.project_id == id)
    {
        cleanup_worktree(s, &project, cleanup, force)?;
    }
    store.delete_project(id).map_err(err)
}

/// `branch`: run in a new worktree on this new branch, based on the project folder's
/// current commit. None: run in the project folder itself.
#[tauri::command(async)]
#[specta::specta]
pub fn session_create(
    store: State<'_, Store>,
    project_id: u32,
    agent: Agent,
    bypass: bool,
    title: String,
    branch: Option<String>,
) -> CmdResult<Session> {
    let project = project_of(&store, project_id)?;
    let (cwd, base, base_branch) = match &branch {
        None => (project.path.clone(), None, None),
        Some(branch) => {
            let git = Git::new(session_env());
            let dir = Path::new(&project.path);
            let repo = git
                .toplevel(dir)
                .ok_or("This project isn't in a git repository.")?;
            git.check_branch(&repo, branch)?; // before the name becomes a path
            let base = git.head(dir)?;
            let wt = worktree_path(&project, branch);
            if let Some(parent) = wt.parent() {
                std::fs::create_dir_all(parent).map_err(err)?;
            }
            git.add_worktree(&repo, &wt, branch, &base)?;
            // A project inside a bigger repo runs in the same subfolder of the worktree.
            let sub = dir.strip_prefix(&repo).unwrap_or(Path::new(""));
            let cwd = wt.join(sub).to_string_lossy().into_owned();
            (cwd, Some(base), git.current_branch(dir))
        }
    };
    let claude_id = match agent {
        Agent::Claude => Some(uuid_v4().map_err(err)?),
        _ => None,
    };
    store
        .create_session(NewSession {
            project_id,
            agent,
            agent_session_id: claude_id.as_deref(),
            title: &title,
            cwd: &cwd,
            bypass: bypass && agent != Agent::Shell,
            config: selected_config(&store, agent)?.as_deref(),
            branch: branch.as_deref(),
            base: base.as_deref(),
            base_branch: base_branch.as_deref(),
        })
        .map_err(err)
}

#[tauri::command(async)]
#[specta::specta]
pub fn session_delete(
    store: State<'_, Store>,
    id: u32,
    cleanup: Cleanup,
    force: bool,
) -> CmdResult<()> {
    let s = store.session(id).map_err(err)?;
    cleanup_worktree(&s, &project_of(&store, s.project_id)?, cleanup, force)?;
    store.delete_session(id).map_err(err)
}

/// The session's repository top folder and what its changes are measured from.
fn diff_target(store: &Store, id: u32) -> CmdResult<(PathBuf, String)> {
    let s = store.session(id).map_err(err)?;
    let root = Git::new(session_env())
        .toplevel(Path::new(&s.cwd))
        .ok_or("Not a git repository.")?;
    // Worktree: everything since it started. Current checkout: uncommitted changes.
    Ok((root, s.base.unwrap_or_else(|| "HEAD".into())))
}

#[tauri::command(async)]
#[specta::specta]
pub fn diff_files(store: State<'_, Store>, id: u32) -> CmdResult<Vec<FileChange>> {
    let (root, base) = diff_target(&store, id)?;
    Git::new(session_env()).changes(&root, &base).map_err(err)
}

#[tauri::command(async)]
#[specta::specta]
pub fn diff_file(
    store: State<'_, Store>,
    id: u32,
    path: String,
    untracked: bool,
) -> CmdResult<String> {
    let (root, base) = diff_target(&store, id)?;
    Git::new(session_env())
        .file_diff(&root, &base, &path, untracked)
        .map_err(err)
}

/// Refresh signals (`diff-changed`) for the session the Changes tab shows, while `on`.
#[tauri::command(async)]
#[specta::specta]
pub fn diff_watch(
    store: State<'_, Store>,
    panel: State<'_, Panel>,
    id: u32,
    on: bool,
) -> CmdResult<()> {
    let root = if on {
        Some(diff_target(&store, id)?.0)
    } else {
        None
    };
    panel.watch_diff(id, root).map_err(err)
}

#[tauri::command(async)]
#[specta::specta]
pub fn git_state(store: State<'_, Store>, id: u32) -> CmdResult<BranchState> {
    let (root, _) = diff_target(&store, id)?;
    Git::new(session_env()).branch_state(&root)
}

/// Commits exactly the checked files of the session's repository.
#[tauri::command(async)]
#[specta::specta]
pub fn git_commit(
    store: State<'_, Store>,
    id: u32,
    files: Vec<String>,
    message: String,
) -> CmdResult<()> {
    let (root, _) = diff_target(&store, id)?;
    Git::new(session_env()).commit(&root, &files, &message)
}

#[tauri::command(async)]
#[specta::specta]
pub fn git_push(store: State<'_, Store>, id: u32) -> CmdResult<()> {
    let (root, _) = diff_target(&store, id)?;
    Git::new(session_env()).push(&root)
}

/// An executable on the session PATH (the user's login PATH, where gh lives).
fn find_tool(name: &str) -> Option<PathBuf> {
    let path = session_env().iter().find(|(k, _)| k == "PATH")?.1.clone();
    std::env::split_paths(&path)
        .map(|d| d.join(name))
        .find(|p| p.is_file())
}

/// The user's browser shows it; AgentCode itself makes no request.
fn open_url(url: &str) -> CmdResult<()> {
    let opener = if cfg!(target_os = "macos") {
        "/usr/bin/open"
    } else {
        "xdg-open"
    };
    std::process::Command::new(opener)
        .arg(url)
        .status()
        .map_err(|e| format!("{opener}: {e}"))?
        .success()
        .then_some(())
        .ok_or_else(|| format!("Couldn't open {url}"))
}

/// Pushes if needed, then shows the branch's pull request: the existing one, or GitHub's
/// new-PR page (via `gh pr create --web`, else the compare URL). Only git, gh and the
/// browser reach the network, and only because the user clicked.
#[tauri::command(async)]
#[specta::specta]
pub fn git_open_pr(store: State<'_, Store>, id: u32) -> CmdResult<()> {
    let s = store.session(id).map_err(err)?;
    let (root, _) = diff_target(&store, id)?;
    let git = Git::new(session_env());
    let st = git.branch_state(&root)?;
    let branch = st.branch.clone().ok_or("Not on a branch.")?;
    if st.upstream.is_none() || st.ahead > 0 {
        git.push(&root)?;
    }
    let base = s.base_branch.filter(|b| *b != branch);
    if let Some(gh) = find_tool("gh") {
        let run = |args: &[&str]| {
            std::process::Command::new(&gh)
                .env_clear()
                .envs(session_env().iter().map(|(k, v)| (k, v)))
                .current_dir(&root)
                .args(args)
                .stdin(std::process::Stdio::null())
                .output()
        };
        if let Ok(out) = run(&["pr", "view", &branch, "--json", "url", "-q", ".url"])
            && out.status.success()
        {
            let url = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            if url.starts_with("https://") {
                return open_url(&url);
            }
        }
        let mut args = vec!["pr", "create", "--web", "--head", branch.as_str()];
        if let Some(b) = &base {
            args.extend(["--base", b.as_str()]);
        }
        if run(&args).is_ok_and(|o| o.status.success()) {
            return Ok(());
        }
    }
    let remote = st.remote.ok_or("This repository has no remote.")?;
    let url = git.remote_url(&root, &remote)?;
    match git_ops::github_compare_url(&url, base.as_deref(), &branch) {
        Some(compare) => open_url(&compare),
        None => Err(format!(
            "Pushed {branch}. Open the pull request on your git host."
        )),
    }
}

/// While `on`: tool calls so far for the session the Activity tab shows, then `activity`
/// events as the CLI appends. None: stopped, or no transcript yet (ask again later).
#[tauri::command(async)]
#[specta::specta]
pub fn activity_watch(
    store: State<'_, Store>,
    panel: State<'_, Panel>,
    id: u32,
    on: bool,
) -> CmdResult<Option<Vec<ToolEvent>>> {
    let file = if on {
        let s = store.session(id).map_err(err)?;
        let (_, _, config) = command_for(&s, true, &home(), &mut session_env().to_vec())?;
        match (s.agent, config, &s.agent_session_id) {
            (Agent::Claude, Some(dir), Some(cid)) => claude_transcript(&dir, cid),
            (Agent::Codex, Some(dir), Some(cid)) => {
                let dir = std::fs::canonicalize(&dir).unwrap_or(dir);
                observer::find_rollout(&dir, cid)
            }
            _ => None,
        }
        .map(|f| (s.agent, f))
    } else {
        None
    };
    Ok(panel.watch_activity(id, file))
}

/// Starts (or resumes) a stored session in a new PTY.
// async: may block on the login-shell env lookup, so keep it off the main thread.
#[tauri::command(async)]
#[specta::specta]
#[allow(clippy::too_many_arguments)]
pub fn session_start(
    app: AppHandle,
    host: State<'_, PtyHost>,
    store: State<'_, Store>,
    observer: State<'_, Observer>,
    session_id: u32,
    resume: bool,
    cols: u16,
    rows: u16,
    on_data: Channel<PtyBytes>,
    on_exit: Channel<u32>,
) -> CmdResult<PtyId> {
    let s = store.session(session_id).map_err(err)?;
    let mut env = session_env().to_vec();
    let (program, args, config) = command_for(&s, resume, &home(), &mut env)?;
    let cwd = if Path::new(&s.cwd).is_dir() {
        PathBuf::from(&s.cwd)
    } else if s.branch.is_some() {
        // Never run a worktree session somewhere else.
        return Err(format!("Worktree missing: {}", s.cwd));
    } else {
        home()
    };
    let codex = (s.agent == Agent::Codex).then(|| CodexSpec {
        home: config.clone().expect("codex has a config folder"),
        cwd: s.cwd.clone(),
        known_id: s.agent_session_id.clone().filter(|_| resume),
    });
    let on_notify: Option<Box<dyn FnMut(Alert) + Send>> = match s.agent {
        Agent::Claude => {
            env.push(("AGENTCODE_SESSION".into(), session_id.to_string()));
            env.push((
                "AGENTCODE_SOCK".into(),
                observer.sock().to_string_lossy().into_owned(),
            ));
            // Linux hooks run our own executable (`--hook`); see observer::HOOK_COMMAND.
            if let Ok(exe) = std::env::current_exe() {
                env.push(("AGENTCODE_EXE".into(), exe.to_string_lossy().into_owned()));
            }
            None
        }
        // Codex rings the terminal as the user configured it (see observer::ALERT_SETTLE).
        Agent::Codex => {
            let app = app.clone();
            Some(Box::new(move |alert| {
                let text = match alert {
                    Alert::Bell => None,
                    Alert::Notify(text) => Some(text),
                };
                app.state::<Observer>().alert(session_id, text)
            }))
        }
        Agent::Shell => None,
    };
    let generation = observer.track(session_id, s.title.clone(), codex);
    let id = host
        .spawn(
            SpawnOpts {
                program,
                args,
                cwd,
                env,
                cols,
                rows,
                on_notify,
            },
            Box::new(move |bytes| {
                let _ = on_data.send(PtyBytes(bytes));
            }),
            Box::new(move |code| {
                app.state::<Observer>().forget(session_id, generation);
                let _ = on_exit.send(code);
            }),
        )
        .map_err(|e| {
            observer.forget(session_id, generation);
            err(e)
        })?;
    observer.spawned(session_id, generation, id);
    let _ = store.touch_session(session_id);
    Ok(id)
}

#[tauri::command]
#[specta::specta]
pub fn pty_write(host: State<'_, PtyHost>, id: PtyId, data: String) -> CmdResult<()> {
    host.write(id, data.as_bytes()).map_err(err)
}

/// xterm's onBinary (legacy X10 mouse reports): bytes that aren't valid UTF-8.
#[tauri::command]
#[specta::specta]
pub fn pty_write_binary(host: State<'_, PtyHost>, id: PtyId, data: Vec<u8>) -> CmdResult<()> {
    host.write(id, &data).map_err(err)
}

#[tauri::command]
#[specta::specta]
pub fn pty_resize(host: State<'_, PtyHost>, id: PtyId, cols: u16, rows: u16) -> CmdResult<()> {
    host.resize(id, cols, rows).map_err(err)
}

/// Hidden sessions buffer output in Rust; showing one flushes it (perf rule 4).
#[tauri::command]
#[specta::specta]
pub fn pty_set_visible(host: State<'_, PtyHost>, id: PtyId, visible: bool) -> CmdResult<()> {
    host.set_visible(id, visible).map_err(err)
}

#[tauri::command]
#[specta::specta]
pub fn pty_close(host: State<'_, PtyHost>, id: PtyId) -> CmdResult<()> {
    host.close(id).map_err(err)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kv(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn session_env_never_carries_parent_agent_markers() {
        let polluted = kv(&[
            ("HOME", "/h"),
            ("PATH", "/usr/bin"),
            ("SSH_AUTH_SOCK", "/s"),
            ("CLAUDECODE", "1"),
            ("CLAUDE_CODE_CHILD_SESSION", "1"),
            ("CLAUDE_CONFIG_DIR", "/parent"),
            ("CODEX_SANDBOX", "seatbelt"),
        ]);
        // Shell lookup failed: our env minus markers.
        let env = session_env_from(None, polluted.clone());
        assert!(!env.iter().any(|(k, _)| is_agent_marker(k)), "{env:?}");
        assert!(env.contains(&("PATH".into(), "/usr/bin".into())));
        // Shell lookup worked: exactly the login env, plus passthrough and LANG.
        let env = session_env_from(Some(kv(&[("PATH", "/login"), ("HOME", "/h")])), polluted);
        assert_eq!(
            env,
            kv(&[
                ("PATH", "/login"),
                ("HOME", "/h"),
                ("SSH_AUTH_SOCK", "/s"),
                ("LANG", "en_US.UTF-8")
            ])
        );
    }

    fn session(agent: Agent, bypass: bool, id: Option<&str>) -> Session {
        Session {
            id: 1,
            project_id: 1,
            agent,
            agent_session_id: id.map(str::to_owned),
            config: None,
            title: "t".into(),
            cwd: "/tmp".into(),
            bypass,
            branch: None,
            base: None,
            base_branch: None,
        }
    }

    #[test]
    fn uuid_is_v4_shaped() {
        let u = uuid_v4().unwrap();
        assert_eq!(u.len(), 36);
        assert_eq!(&u[14..15], "4");
        assert!("89ab".contains(&u[19..20]));
        assert_ne!(u, uuid_v4().unwrap());
    }

    #[test]
    fn config_folder_controls_env_and_transcript_lookup() {
        let root = std::env::temp_dir().join(uuid_v4().unwrap());
        let personal = root.join(".claude_personal");
        let transcript_dir = personal.join("projects/project");
        std::fs::create_dir_all(&transcript_dir).unwrap();
        std::fs::create_dir_all(root.join(".codex-work")).unwrap();
        std::fs::create_dir_all(root.join(".claudette")).unwrap(); // not a config sibling
        std::fs::write(root.join(".claude.json"), "").unwrap(); // a file, not a folder
        std::fs::write(transcript_dir.join("example.jsonl"), "").unwrap();
        assert_eq!(
            config_options(&root, ".claude"),
            [".claude", ".claude_personal"]
        );
        assert_eq!(config_options(&root, ".codex"), [".codex", ".codex-work"]);

        let mut s = session(Agent::Claude, false, Some("example"));
        let mut env = kv(&[("CLAUDE_CONFIG_DIR", "/from-shell")]);
        s.config = Some(".claude".into());
        let (_, args, _) = command_for(&s, true, &root, &mut env).unwrap();
        assert_eq!(args[1], "--session-id");
        assert!(
            env.is_empty(),
            "default folder: the CLI's own default, no override"
        );

        s.config = Some(".claude_personal".into());
        let (_, args, dir) = command_for(&s, true, &root, &mut env).unwrap();
        assert_eq!(args[1], "--resume");
        assert_eq!(dir, Some(personal.clone()));
        assert_eq!(
            env,
            kv(&[("CLAUDE_CONFIG_DIR", personal.to_str().unwrap())])
        );
        s.config = Some(".claude_missing".into());
        assert!(command_for(&s, true, &root, &mut env).is_err());

        let mut codex = session(Agent::Codex, false, None);
        codex.config = Some(".codex-work".into());
        let mut env = Vec::new();
        command_for(&codex, true, &root, &mut env).unwrap();
        assert_eq!(
            env,
            kv(&[("CODEX_HOME", root.join(".codex-work").to_str().unwrap())])
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn agent_flags_follow_the_session_choice() {
        let command_for = |s: &Session, resume| {
            let (p, a, _) =
                super::command_for(s, resume, Path::new("/unused"), &mut Vec::new()).unwrap();
            (p, a)
        };
        let new_id = "00000000-0000-4000-8000-00000000abcd"; // no transcript exists
        let (p, a) = command_for(&session(Agent::Claude, false, Some(new_id)), false);
        assert_eq!(p, "claude");
        assert_eq!(
            a[..3],
            [
                "--allow-dangerously-skip-permissions",
                "--session-id",
                new_id
            ]
        );
        assert_eq!(
            a[3..],
            ["--settings".to_owned(), observer::claude_settings()]
        );
        let (_, a) = command_for(&session(Agent::Claude, true, Some(new_id)), true);
        assert_eq!(a[0], "--dangerously-skip-permissions");

        let (p, a) = command_for(&session(Agent::Codex, false, None), false);
        assert_eq!(
            (p.as_str(), a.len()),
            ("codex", 0),
            "Codex runs as the user configured it"
        );
        let (_, a) = command_for(&session(Agent::Codex, true, None), true);
        assert_eq!(a[0], "resume", "unbound: Codex's own picker");
        assert_eq!(
            a.last().unwrap(),
            "--dangerously-bypass-approvals-and-sandbox"
        );
        let (_, a) = command_for(&session(Agent::Codex, false, Some("019a")), true);
        assert_eq!(a[..2], ["resume", "019a"], "bound: straight back in");

        let (_, a) = command_for(&session(Agent::Shell, true, None), false);
        assert_eq!(a, ["-l"], "shell never gets agent flags");
    }
}
