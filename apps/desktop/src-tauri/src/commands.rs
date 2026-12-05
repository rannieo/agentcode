//! IPC commands. Thin glue between the UI and the Tauri-free core crates.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::observer::{self, CodexSpec, Observer};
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
    std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".into())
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

/// Random v4 UUID from the kernel CSPRNG (macOS only, so /dev/urandom always exists).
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

/// Has claude written a transcript for this session id? Read-only lookup in the CLI's
/// own data dir; decides `--resume <id>` vs starting fresh with `--session-id <id>`.
fn claude_transcript_exists(config: &Path, id: &str) -> bool {
    let dir = config.join("projects");
    let file = format!("{id}.jsonl");
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .any(|e| e.path().join(&file).is_file())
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
                let flag = if claude_transcript_exists(config, id) {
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

#[tauri::command]
#[specta::specta]
pub fn project_delete(store: State<'_, Store>, id: u32) -> CmdResult<()> {
    store.delete_project(id).map_err(err)
}

#[tauri::command]
#[specta::specta]
pub fn session_create(
    store: State<'_, Store>,
    project_id: u32,
    agent: Agent,
    bypass: bool,
    title: String,
) -> CmdResult<Session> {
    let project = store
        .projects()
        .map_err(err)?
        .into_iter()
        .find(|p| p.id == project_id)
        .ok_or("unknown project")?;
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
            cwd: &project.path,
            bypass: bypass && agent != Agent::Shell,
            config: selected_config(&store, agent)?.as_deref(),
        })
        .map_err(err)
}

#[tauri::command]
#[specta::specta]
pub fn session_delete(store: State<'_, Store>, id: u32) -> CmdResult<()> {
    store.delete_session(id).map_err(err)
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
