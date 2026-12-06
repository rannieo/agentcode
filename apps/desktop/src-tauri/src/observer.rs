//! Step 4: which sessions are working, need you, or are done. Native signals only:
//! - Claude: hooks from a per-session `--settings`, piped by macOS's `nc` to our socket.
//! - Codex: its own OSC 9 notifications (PTY) and its rollout file (FSEvents).
//!
//! Nothing here writes to any CLI config.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::tail::Tail;
use notify::Watcher;
use pty_host::{PtyHost, SessionId as PtyId};
use serde_json::{Value, json};
use tauri::{AppHandle, Emitter, Manager, Runtime, Wry};

#[derive(Clone, Copy, PartialEq, Eq, Debug, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Activity {
    Working,
    Needs,
    Done,
    Idle,
}

#[derive(Debug, PartialEq)]
pub enum Signal {
    Working,
    /// Waiting on the user; the CLI's own words.
    Needs(String),
    Done,
    Idle,
    /// Codex wrote a result after the user acted (tool output, user message).
    Progress,
    /// The CLI's id for the session (Claude SessionStart, e.g. after `/clear`).
    Bind(String),
}

/// Every Claude hook runs this. The first line names our session (the env survives
/// `/clear`, the payload's session_id doesn't); always exits 0 with no output, so it can't
/// block or steer Claude. `-w 1`: at most 1s if AgentCode hangs.
#[cfg(target_os = "macos")]
const HOOK_COMMAND: &str = r#"{ printf '%s\n' "$AGENTCODE_SESSION"; cat; } | /usr/bin/nc -w 1 -U "$AGENTCODE_SOCK" >/dev/null 2>&1; exit 0"#;

/// Linux has no dependable `nc -U`: AgentCode's own executable forwards the payload
/// (`--hook`, see `forward_hook`), exiting before any GUI starts.
#[cfg(target_os = "linux")]
const HOOK_COMMAND: &str = r#""$AGENTCODE_EXE" --hook >/dev/null 2>&1; exit 0"#;

/// `agentcode --hook`: what `nc` does on macOS. The session line, then the payload from
/// stdin, to our socket; at most 1s if AgentCode hangs.
pub fn forward_hook(session: &str, sock: &Path, mut payload: impl Read) -> std::io::Result<()> {
    use std::io::Write;
    let mut s = std::os::unix::net::UnixStream::connect(sock)?;
    s.set_write_timeout(Some(Duration::from_secs(1)))?;
    writeln!(s, "{session}")?;
    std::io::copy(&mut payload, &mut s)?;
    Ok(())
}

/// Inline JSON for Claude's own `--settings` flag (the "flag" settings source; adds to the
/// user's hooks, writes nothing).
pub fn claude_settings() -> String {
    let hook = json!([{ "hooks": [{ "type": "command", "command": HOOK_COMMAND, "timeout": 2 }] }]);
    json!({ "hooks": {
        "SessionStart": hook,
        "UserPromptSubmit": hook,
        "Notification": hook,
        "Stop": hook,
        "PostToolUse": hook,
        // Tools that wait for the user without a permission prompt.
        "PreToolUse": [{ "matcher": "AskUserQuestion|ExitPlanMode", "hooks": hook[0]["hooks"] }],
    }})
    .to_string()
}

/// Codex runs exactly as the user configured it (any `-c` would move it off its shared
/// background server). By default it rings the terminal bell, when unfocused, both for
/// "needs you" and for "turn complete"; the rollout tells them apart: no `task_complete`
/// within this window means it's waiting for the user.
const ALERT_SETTLE: Duration = Duration::from_millis(1500);

fn claude_signal(v: &Value) -> Option<Signal> {
    let s = |k: &str| v.get(k).and_then(Value::as_str);
    match s("hook_event_name")? {
        "SessionStart" => s("session_id").map(|id| Signal::Bind(id.into())),
        "UserPromptSubmit" | "PostToolUse" => Some(Signal::Working),
        "Stop" => Some(Signal::Done),
        "Notification" => match s("notification_type") {
            Some("permission_prompt" | "elicitation_dialog") => Some(Signal::Needs(
                s("message").unwrap_or("Waiting for you").into(),
            )),
            _ => None, // idle_prompt: Stop already said done
        },
        "PreToolUse" => {
            let question = v.pointer("/tool_input/questions/0/question");
            match s("tool_name")? {
                "AskUserQuestion" => Some(Signal::Needs(
                    question
                        .and_then(Value::as_str)
                        .unwrap_or("Claude has a question")
                        .into(),
                )),
                "ExitPlanMode" => Some(Signal::Needs("Plan ready for review".into())),
                _ => None,
            }
        }
        _ => None,
    }
}

fn codex_signal(line: &str) -> Option<Signal> {
    let v: Value = serde_json::from_str(line).ok()?;
    let p = v.get("payload")?;
    let kind = p.get("type").and_then(Value::as_str)?;
    match (v.get("type")?.as_str()?, kind) {
        ("event_msg", "task_started") => Some(Signal::Working),
        ("event_msg", "task_complete") => Some(Signal::Done),
        ("event_msg", "turn_aborted") => Some(Signal::Idle),
        ("response_item", t)
            if t.ends_with("_output")
                || (t == "message" && p.get("role").and_then(Value::as_str) == Some("user")) =>
        {
            Some(Signal::Progress)
        }
        _ => None,
    }
}

/// `<first line: our session id>\n<Claude hook JSON>`
fn parse_hook(buf: &[u8]) -> Option<(u32, Signal)> {
    let (id, payload) = std::str::from_utf8(buf).ok()?.split_once('\n')?;
    let v: Value = serde_json::from_str(payload).ok()?;
    Some((id.trim().parse().ok()?, claude_signal(&v)?))
}

// Note: guard against a rollout line flushed just after the prompt appeared; compare
// line timestamps if it ever misfires.
const LATE_FLUSH: Duration = Duration::from_secs(1);

struct Tracked {
    generation: u64,
    title: String,
    pty: Option<PtyId>,
    activity: Option<Activity>,
    needs_at: Instant,
    started: Instant,
    /// A Codex alert waiting for ALERT_SETTLE.
    alert_at: Option<Instant>,
    rollout: Option<Rollout>,
}

impl Tracked {
    /// True when the activity changed.
    fn apply(&mut self, sig: &Signal, now: Instant) -> bool {
        let next = match sig {
            Signal::Working => Activity::Working,
            Signal::Needs(_) => {
                self.needs_at = now;
                Activity::Needs
            }
            Signal::Done | Signal::Idle => {
                self.alert_at = None;
                if *sig == Signal::Done {
                    Activity::Done
                } else {
                    Activity::Idle
                }
            }
            Signal::Progress
                if self.activity == Some(Activity::Needs)
                    && now.duration_since(self.needs_at) > LATE_FLUSH =>
            {
                Activity::Working
            }
            Signal::Progress | Signal::Bind(_) => return false,
        };
        let changed = self.activity != Some(next);
        self.activity = Some(next);
        changed
    }
}

struct Rollout {
    /// CODEX_HOME, canonical (FSEvents reports real paths).
    home: PathBuf,
    cwd: String,
    file: Option<PathBuf>,
    offset: u64,
}

pub struct CodexSpec {
    pub home: PathBuf,
    pub cwd: String,
    pub known_id: Option<String>,
}

#[derive(Default)]
struct State {
    sessions: HashMap<u32, Tracked>,
}

/// A notify watcher and the paths it watches. Never call into one while holding `state`:
/// adding a watch waits for the watcher's thread, which may be waiting on `state`.
struct Watching<W> {
    watcher: Option<W>,
    paths: Vec<PathBuf>,
}

impl<W> Default for Watching<W> {
    fn default() -> Self {
        Self {
            watcher: None,
            paths: Vec::new(),
        }
    }
}

pub struct Observer<R: Runtime = Wry> {
    app: AppHandle<R>,
    sock: PathBuf,
    generation: AtomicU64,
    state: Mutex<State>,
    /// FSEvents on each CODEX_HOME's sessions folder: finds new rollout files. It reports a
    /// file's writes only when the file is closed (Codex keeps it open), so:
    dirs: Mutex<Watching<notify::RecommendedWatcher>>,
    /// kqueue on each followed rollout file: every append.
    files: Tail,
}

impl<R: Runtime> Observer<R> {
    /// Binds the hook socket (mode 0600) and starts serving it.
    pub fn start(app: &AppHandle<R>, dir: &Path) -> std::io::Result<Self> {
        let sock = dir.join("observer.sock");
        let _ = std::fs::remove_file(&sock);
        // Note: sun_path is 104 bytes; very long home paths fail here and the badge stays quiet.
        let listener = UnixListener::bind(&sock)?;
        std::fs::set_permissions(&sock, std::fs::Permissions::from_mode(0o600))?;
        let handle = app.clone();
        std::thread::Builder::new()
            .name("observer-sock".into())
            .spawn(move || serve(handle, listener))?;
        let handle = app.clone();
        let files = Tail::start(move |path| {
            handle.state::<Observer<R>>().rollout_changed(path);
        })?;
        let handle = app.clone();
        notice::init(Box::new(move |id| reveal(&handle, id)));
        Ok(Self {
            app: app.clone(),
            sock,
            generation: AtomicU64::new(0),
            state: Mutex::default(),
            dirs: Mutex::default(),
            files,
        })
    }

    pub fn sock(&self) -> &Path {
        &self.sock
    }

    pub fn shutdown(&self) {
        let _ = std::fs::remove_file(&self.sock);
    }

    /// Start following a session that is about to spawn. Returns its generation, so a late
    /// exit of an earlier run can't drop the new one.
    pub fn track(&self, id: u32, title: String, codex: Option<CodexSpec>) -> u64 {
        let generation = self.generation.fetch_add(1, Ordering::Relaxed);
        let rollout = codex.map(|c| {
            let home = std::fs::canonicalize(&c.home).unwrap_or(c.home);
            let file = c
                .known_id
                .as_deref()
                .and_then(|cid| find_rollout(&home, cid));
            let offset = file
                .as_deref()
                .and_then(|f| f.metadata().ok())
                .map_or(0, |m| m.len());
            Rollout {
                home,
                cwd: c.cwd,
                file,
                offset,
            }
        });
        if let Some(r) = &rollout {
            self.watch_home(&r.home);
            if let Some(f) = &r.file {
                self.follow(f);
            }
        }
        let mut st = self.state.lock().unwrap();
        let now = Instant::now();
        st.sessions.insert(
            id,
            Tracked {
                generation,
                title,
                pty: None,
                activity: None,
                needs_at: now,
                started: now,
                alert_at: None,
                rollout,
            },
        );
        drop(st);
        self.changed(id, None, None);
        generation
    }

    pub fn spawned(&self, id: u32, generation: u64, pty: PtyId) {
        if let Some(t) = self.state.lock().unwrap().sessions.get_mut(&id)
            && t.generation == generation
        {
            t.pty = Some(pty);
        }
    }

    pub fn forget(&self, id: u32, generation: u64) {
        let mut st = self.state.lock().unwrap();
        if st
            .sessions
            .get(&id)
            .is_some_and(|t| t.generation == generation)
        {
            let file = st.sessions.remove(&id).and_then(|t| t.rollout?.file);
            drop(st);
            if let Some(f) = file {
                self.unfollow(&f);
            }
            self.changed(id, None, None);
        }
    }

    /// Codex rang (BEL, or OSC 9 if the user chose it). Needs you, unless the turn completes
    /// right after.
    pub fn alert(&self, id: u32, text: Option<String>) {
        let at = Instant::now();
        {
            let mut st = self.state.lock().unwrap();
            let Some(t) = st.sessions.get_mut(&id) else {
                return;
            };
            if !matches!(t.activity, None | Some(Activity::Working)) {
                return;
            }
            t.alert_at = Some(at);
        }
        let app = self.app.clone();
        std::thread::spawn(move || {
            std::thread::sleep(ALERT_SETTLE);
            app.state::<Observer<R>>().alert_settled(id, at, text);
        });
    }

    fn alert_settled(&self, id: u32, at: Instant, text: Option<String>) {
        let waiting = self
            .state
            .lock()
            .unwrap()
            .sessions
            .get(&id)
            .is_some_and(|t| {
                t.alert_at == Some(at) && matches!(t.activity, None | Some(Activity::Working))
            });
        if waiting {
            let text = text.unwrap_or_else(|| "Codex needs you".into());
            self.signal(id, vec![Signal::Needs(text)], false);
        }
    }

    pub fn signal(&self, id: u32, signals: Vec<Signal>, quiet: bool) {
        let now = Instant::now();
        let mut binds = Vec::new();
        let mut last = None;
        {
            let mut st = self.state.lock().unwrap();
            let Some(t) = st.sessions.get_mut(&id) else {
                return;
            };
            for sig in signals {
                if let Signal::Bind(cid) = &sig {
                    binds.push(cid.clone());
                }
                if t.apply(&sig, now) {
                    let text = match sig {
                        Signal::Needs(text) => Some(text),
                        Signal::Done => Some("Finished".into()),
                        _ => None,
                    };
                    last = Some((t.activity, text.filter(|_| !quiet)));
                }
            }
        }
        for cid in binds {
            let _ = self
                .app
                .state::<store::Store>()
                .set_agent_session_id(id, &cid);
        }
        if let Some((activity, text)) = last {
            self.changed(id, activity, text);
        }
    }

    /// Tell the UI, update the Dock badge, and notify if the user isn't looking.
    fn changed(&self, id: u32, activity: Option<Activity>, text: Option<String>) {
        let (needing, title, pty) = {
            let st = self.state.lock().unwrap();
            let t = st.sessions.get(&id);
            (
                st.sessions
                    .values()
                    .filter(|t| t.activity == Some(Activity::Needs))
                    .count() as i64,
                t.map(|t| t.title.clone()),
                t.and_then(|t| t.pty),
            )
        };
        let _ = self.app.emit(
            "session-activity",
            json!({ "id": id, "activity": activity }),
        );
        let window = self.app.get_webview_window("main");
        if let Some(w) = &window {
            let _ = w.set_badge_count((needing > 0).then_some(needing));
        }
        if let (Some(text), Some(title)) = (text, title) {
            let on_screen = pty.is_some_and(|p| self.app.state::<PtyHost>().is_visible(p))
                && window.is_some_and(|w| w.is_focused().unwrap_or(false));
            if !on_screen {
                notice::post(id, &title, &text);
            }
        }
    }

    fn watch_home(&self, home: &Path) {
        let mut dirs = self.dirs.lock().unwrap();
        if dirs.paths.iter().any(|h| h == home) {
            return;
        }
        if dirs.watcher.is_none() {
            let app = self.app.clone();
            // FSEvents (not kqueue): one stream for the whole tree, no descriptor per file.
            dirs.watcher =
                notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
                    if let Ok(ev) = res {
                        for path in ev.paths.iter().filter(|p| is_rollout(p)) {
                            app.state::<Observer<R>>().rollout_seen(path);
                        }
                    }
                })
                .ok();
        }
        let sessions = home.join("sessions");
        // Never create folders in the CLI's home; watch the home itself until Codex does.
        let dir = if sessions.is_dir() {
            sessions
        } else {
            home.into()
        };
        if let Some(w) = dirs.watcher.as_mut()
            && w.watch(&dir, notify::RecursiveMode::Recursive).is_ok()
        {
            dirs.paths.push(home.into());
        }
    }

    fn follow(&self, file: &Path) {
        self.files.follow(file);
    }

    fn unfollow(&self, file: &Path) {
        self.files.unfollow(file);
    }

    /// FSEvents saw a rollout file. Follow it while some Codex session of that home is
    /// still looking for its file.
    fn rollout_seen(&self, path: &Path) {
        let wanted = self.state.lock().unwrap().sessions.values().any(|t| {
            t.rollout
                .as_ref()
                .is_some_and(|r| r.file.is_none() && path.starts_with(&r.home))
        });
        if wanted {
            self.follow(path);
        }
        self.rollout_changed(path);
    }

    fn rollout_changed(&self, path: &Path) {
        let (id, signals, quiet, bind) = {
            let mut st = self.state.lock().unwrap();
            let bound = st.sessions.iter().find_map(|(id, t)| {
                t.rollout
                    .as_ref()
                    .is_some_and(|r| r.file.as_deref() == Some(path))
                    .then_some(*id)
            });
            let (id, quiet, bind) = match bound {
                Some(id) => (id, false, None),
                None => {
                    // An unbound Codex session of this CODEX_HOME and folder, oldest first.
                    // Note: a Codex started outside AgentCode in the same folder at the
                    // same moment could be taken for ours.
                    let Some((cid, cwd)) = read_meta(path) else {
                        return; // first line not written yet; kqueue reports when it is
                    };
                    let Some(id) = st
                        .sessions
                        .iter()
                        .filter(|(_, t)| {
                            t.rollout.as_ref().is_some_and(|r| {
                                r.file.is_none() && path.starts_with(&r.home) && r.cwd == cwd
                            })
                        })
                        .min_by_key(|(_, t)| t.started)
                        .map(|(id, _)| *id)
                    else {
                        drop(st);
                        self.unfollow(path); // not ours
                        return;
                    };
                    // Catching up on history: state only, no notifications.
                    (id, true, Some(cid))
                }
            };
            let t = st.sessions.get_mut(&id).expect("found above");
            if bind.is_some() {
                let r = t.rollout.as_mut().expect("filtered on rollout");
                r.file = Some(path.into());
                r.offset = 0;
            }
            let r = t.rollout.as_mut().expect("tracked rollout");
            let signals: Vec<_> = read_lines(path, &mut r.offset)
                .iter()
                .filter_map(|l| codex_signal(l))
                .collect();
            (id, signals, quiet, bind)
        };
        if let Some(cid) = bind {
            let _ = self
                .app
                .state::<store::Store>()
                .set_agent_session_id(id, &cid);
        }
        if !signals.is_empty() {
            self.signal(id, signals, quiet);
        }
    }
}

fn serve<R: Runtime>(app: AppHandle<R>, listener: UnixListener) {
    // One at a time: keeps each session's hook events in order.
    for conn in listener.incoming() {
        let Ok(mut conn) = conn else { continue };
        let _ = conn.set_read_timeout(Some(Duration::from_secs(2)));
        let mut buf = Vec::new();
        if Read::by_ref(&mut conn)
            .take(4 << 20)
            .read_to_end(&mut buf)
            .is_err()
        {
            continue;
        }
        if let Some((id, sig)) = parse_hook(&buf) {
            app.state::<Observer<R>>().signal(id, vec![sig], false);
        }
    }
}

fn is_rollout(p: &Path) -> bool {
    p.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with("rollout-") && n.ends_with(".jsonl"))
}

/// `<home>/sessions/YYYY/MM/DD/rollout-<time>-<id>.jsonl`
pub(crate) fn find_rollout(home: &Path, id: &str) -> Option<PathBuf> {
    let suffix = format!("-{id}.jsonl");
    let dirs = |p: &Path| -> Vec<PathBuf> {
        std::fs::read_dir(p)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .collect()
    };
    dirs(&home.join("sessions"))
        .iter()
        .flat_map(|y| dirs(y))
        .flat_map(|m| dirs(&m))
        .flat_map(|d| dirs(&d))
        .find(|f| f.to_str().is_some_and(|s| s.ends_with(&suffix)))
}

/// The rollout's first line: `session_meta` with Codex's session id and folder.
fn read_meta(path: &Path) -> Option<(String, String)> {
    let mut line = String::new();
    BufReader::new(File::open(path).ok()?)
        .read_line(&mut line)
        .ok()?;
    let v: Value = serde_json::from_str(&line).ok()?;
    let p = v.get("payload")?;
    (v.get("type")?.as_str()? == "session_meta").then_some(())?;
    Some((
        p.get("id")?.as_str()?.to_owned(),
        p.get("cwd")?.as_str()?.to_owned(),
    ))
}

/// Complete lines appended since `offset`; a partly written last line waits for next time.
pub(crate) fn read_lines(path: &Path, offset: &mut u64) -> Vec<String> {
    let Ok(mut f) = File::open(path) else {
        return Vec::new();
    };
    let len = f.metadata().map_or(0, |m| m.len());
    if len < *offset {
        *offset = 0; // rewritten
    }
    let mut buf = Vec::new();
    if f.seek(SeekFrom::Start(*offset)).is_err()
        || f.take(len - *offset).read_to_end(&mut buf).is_err()
    {
        return Vec::new();
    }
    let end = buf.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
    *offset += end as u64;
    String::from_utf8_lossy(&buf[..end])
        .lines()
        .map(str::to_owned)
        .collect()
}

/// Bring AgentCode forward on a session (notification click).
fn reveal<R: Runtime>(app: &AppHandle<R>, id: u32) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
    let _ = app.emit("show-session", id);
}

/// macOS's own notification center (UNUserNotificationCenter), no plugin.
#[cfg(target_os = "macos")]
mod notice {
    use block2::{DynBlock, RcBlock};
    use objc2::rc::Retained;
    use objc2::runtime::{Bool, NSObject, NSObjectProtocol, ProtocolObject};
    use objc2::{AllocAnyThread, DefinedClass, define_class, msg_send};
    use objc2_foundation::{NSError, NSString};
    use objc2_user_notifications::{
        UNAuthorizationOptions, UNMutableNotificationContent, UNNotification,
        UNNotificationPresentationOptions, UNNotificationRequest, UNNotificationResponse,
        UNNotificationSound, UNUserNotificationCenter, UNUserNotificationCenterDelegate,
    };
    /// Brings AgentCode forward on a session.
    pub type Reveal = Box<dyn Fn(u32)>;

    define_class!(
        #[unsafe(super(NSObject))]
        #[name = "AgentCodeNoticeDelegate"]
        #[ivars = Reveal]
        struct Delegate;

        unsafe impl NSObjectProtocol for Delegate {}

        unsafe impl UNUserNotificationCenterDelegate for Delegate {
            // Show banners even while AgentCode is frontmost (the session may be hidden).
            #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
            fn will_present(
                &self,
                _center: &UNUserNotificationCenter,
                _n: &UNNotification,
                done: &DynBlock<dyn Fn(UNNotificationPresentationOptions)>,
            ) {
                done.call((UNNotificationPresentationOptions::Banner
                    | UNNotificationPresentationOptions::List
                    | UNNotificationPresentationOptions::Sound,));
            }

            #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
            fn did_receive(
                &self,
                _center: &UNUserNotificationCenter,
                response: &UNNotificationResponse,
                done: &DynBlock<dyn Fn()>,
            ) {
                let ident = response.notification().request().identifier().to_string();
                if let Some(id) = ident.strip_prefix("session-").and_then(|s| s.parse().ok()) {
                    (self.ivars())(id);
                }
                done.call(());
            }
        }
    );

    /// The notification center aborts the process outside a .app bundle (`tauri dev`).
    fn available() -> bool {
        std::env::current_exe().is_ok_and(|p| p.to_string_lossy().contains(".app/Contents/MacOS/"))
    }

    pub fn init(reveal: Reveal) {
        if !available() {
            return;
        }
        let this = Delegate::alloc().set_ivars(reveal);
        let delegate: Retained<Delegate> = unsafe { msg_send![super(this), init] };
        UNUserNotificationCenter::currentNotificationCenter()
            .setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        // The center holds its delegate weakly; it lives as long as the app.
        std::mem::forget(delegate);
    }

    /// One banner per session: a newer one replaces the older.
    pub fn post(id: u32, title: &str, body: &str) {
        if !available() {
            return;
        }
        let (title, body) = (title.to_owned(), body.to_owned());
        // Asks once (macOS remembers the answer); posts only if allowed.
        let then = RcBlock::new(move |granted: Bool, err: *mut NSError| {
            if !granted.as_bool() {
                // SAFETY: the center passes a valid NSError or null.
                let why = unsafe { err.as_ref() }.map(|e| e.localizedDescription().to_string());
                eprintln!("notifications not allowed: {why:?}");
                return;
            }
            let content = UNMutableNotificationContent::new();
            content.setTitle(&NSString::from_str(&title));
            content.setBody(&NSString::from_str(&body));
            content.setSound(Some(&UNNotificationSound::defaultSound()));
            let request = UNNotificationRequest::requestWithIdentifier_content_trigger(
                &NSString::from_str(&format!("session-{id}")),
                &content,
                None,
            );
            let failed = RcBlock::new(|err: *mut NSError| {
                // SAFETY: the center passes a valid NSError or null.
                if let Some(e) = unsafe { err.as_ref() } {
                    eprintln!("notification not posted: {}", e.localizedDescription());
                }
            });
            UNUserNotificationCenter::currentNotificationCenter()
                .addNotificationRequest_withCompletionHandler(&request, Some(&failed));
        });
        UNUserNotificationCenter::currentNotificationCenter()
            .requestAuthorizationWithOptions_completionHandler(
                UNAuthorizationOptions::Alert | UNAuthorizationOptions::Sound,
                &then,
            );
    }
}

/// The desktop's notification service (org.freedesktop.Notifications) over D-Bus, through
/// gio (already in the tree). Click (the "default" action) focuses the session.
#[cfg(target_os = "linux")]
mod notice {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};

    use gio::prelude::*;
    use gio::{DBusCallFlags, DBusConnection, DBusSignalFlags};
    use gtk::glib::{Variant, VariantTy};

    pub type Reveal = Box<dyn Fn(u32)>;

    const NAME: &str = "org.freedesktop.Notifications";
    const PATH: &str = "/org/freedesktop/Notifications";

    /// Server notification id -> session, and session -> its latest notification (replaced).
    #[derive(Default)]
    struct Ids {
        session_of: HashMap<u32, u32>,
        latest: HashMap<u32, u32>,
    }

    fn ids() -> &'static Mutex<Ids> {
        static IDS: OnceLock<Mutex<Ids>> = OnceLock::new();
        IDS.get_or_init(Mutex::default)
    }

    fn bus() -> Option<DBusConnection> {
        gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE).ok()
    }

    /// Runs on the main thread (setup), so clicks arrive on the GTK main loop.
    pub fn init(reveal: Reveal) {
        let Some(bus) = bus() else { return };
        #[allow(deprecated)]
        bus.signal_subscribe(
            Some(NAME),
            Some(NAME),
            Some("ActionInvoked"),
            Some(PATH),
            None,
            DBusSignalFlags::NONE,
            move |_, _, _, _, _, params| {
                if let Some((nid, action)) = params.get::<(u32, String)>()
                    && action == "default"
                    && let Some(&id) = ids().lock().unwrap().session_of.get(&nid)
                {
                    reveal(id);
                }
            },
        );
    }

    /// One notification per session: a newer one replaces the older.
    pub fn post(id: u32, title: &str, body: &str) {
        let Some(bus) = bus() else { return };
        let replaces = ids().lock().unwrap().latest.get(&id).copied().unwrap_or(0);
        let hints: HashMap<String, Variant> = HashMap::new();
        let args = (
            "AgentCode",
            replaces,
            "",
            title,
            body,
            vec!["default", "Show"],
            hints,
            -1i32,
        );
        let reply = bus.call_sync(
            Some(NAME),
            PATH,
            NAME,
            "Notify",
            Some(&args.to_variant()),
            Some(VariantTy::new("(u)").expect("valid type")),
            DBusCallFlags::NONE,
            2000,
            gio::Cancellable::NONE,
        );
        match reply.map(|r| r.get::<(u32,)>()) {
            Ok(Some((nid,))) => {
                let mut ids = ids().lock().unwrap();
                ids.session_of.insert(nid, id);
                ids.latest.insert(id, nid);
            }
            Ok(None) => {}
            Err(e) => eprintln!("notification not posted: {e}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_hooks_map_to_activity() {
        let sig = |s: &str| claude_signal(&serde_json::from_str(s).unwrap());
        assert_eq!(
            sig(r#"{"hook_event_name":"UserPromptSubmit","prompt":"x"}"#),
            Some(Signal::Working)
        );
        assert_eq!(
            sig(
                r#"{"hook_event_name":"Notification","notification_type":"permission_prompt","message":"Claude needs your permission to use Bash"}"#
            ),
            Some(Signal::Needs(
                "Claude needs your permission to use Bash".into()
            ))
        );
        assert_eq!(
            sig(
                r#"{"hook_event_name":"Notification","notification_type":"idle_prompt","message":"x"}"#
            ),
            None
        );
        assert_eq!(
            sig(
                r#"{"hook_event_name":"PreToolUse","tool_name":"AskUserQuestion","tool_input":{"questions":[{"question":"Which DB?"}]}}"#
            ),
            Some(Signal::Needs("Which DB?".into()))
        );
        assert_eq!(
            sig(r#"{"hook_event_name":"PreToolUse","tool_name":"Bash"}"#),
            None
        );
        assert_eq!(sig(r#"{"hook_event_name":"Stop"}"#), Some(Signal::Done));
        assert_eq!(
            sig(r#"{"hook_event_name":"SessionStart","session_id":"u"}"#),
            Some(Signal::Bind("u".into()))
        );
        assert_eq!(
            parse_hook(b"7\n{\"hook_event_name\":\"Stop\"}"),
            Some((7, Signal::Done))
        );
        assert_eq!(
            parse_hook(b"\n{\"hook_event_name\":\"Stop\"}"),
            None,
            "no session id"
        );
    }

    #[test]
    fn forward_hook_sends_session_line_then_payload() {
        let dir = std::env::temp_dir().join(format!("ac-fwd-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("s.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        let reader = std::thread::spawn(move || {
            let (mut c, _) = listener.accept().unwrap();
            let mut buf = Vec::new();
            c.read_to_end(&mut buf).unwrap();
            buf
        });
        forward_hook("42", &sock, &br#"{"hook_event_name":"Stop"}"#[..]).unwrap();
        assert_eq!(
            parse_hook(&reader.join().unwrap()),
            Some((42, Signal::Done))
        );
        assert!(forward_hook("42", &dir.join("missing.sock"), &b""[..]).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn hook_command_delivers_session_and_payload_and_never_fails() {
        let dir = std::env::temp_dir().join(format!("ac-obs-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("s.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        let run = |sock: &Path| {
            let mut child = std::process::Command::new("/bin/sh")
                .args(["-c", HOOK_COMMAND])
                .env("AGENTCODE_SESSION", "42")
                .env("AGENTCODE_SOCK", sock)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            use std::io::Write;
            child
                .stdin
                .take()
                .unwrap()
                .write_all(br#"{"hook_event_name":"Stop"}"#)
                .unwrap();
            child.wait_with_output().unwrap()
        };
        let reader = std::thread::spawn(move || {
            let (mut c, _) = listener.accept().unwrap();
            let mut buf = Vec::new();
            c.read_to_end(&mut buf).unwrap();
            buf
        });
        let out = run(&sock);
        assert!(out.status.success() && out.stdout.is_empty());
        assert_eq!(
            parse_hook(&reader.join().unwrap()),
            Some((42, Signal::Done))
        );
        // AgentCode not running: still exit 0, silent.
        let out = run(&dir.join("missing.sock"));
        assert!(out.status.success() && out.stdout.is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn claude_settings_register_every_hook() {
        let v: Value = serde_json::from_str(&claude_settings()).unwrap();
        for ev in [
            "SessionStart",
            "UserPromptSubmit",
            "Notification",
            "Stop",
            "PostToolUse",
            "PreToolUse",
        ] {
            assert_eq!(
                v["hooks"][ev][0]["hooks"][0]["command"], HOOK_COMMAND,
                "{ev}"
            );
        }
        assert_eq!(
            v["hooks"]["PreToolUse"][0]["matcher"],
            "AskUserQuestion|ExitPlanMode"
        );
    }

    #[test]
    fn codex_rollout_lines_and_needs_guard() {
        let line = |t: &str, p: &str| format!(r#"{{"timestamp":"x","type":"{t}","payload":{p}}}"#);
        assert_eq!(
            codex_signal(&line("event_msg", r#"{"type":"task_started"}"#)),
            Some(Signal::Working)
        );
        assert_eq!(
            codex_signal(&line("event_msg", r#"{"type":"task_complete"}"#)),
            Some(Signal::Done)
        );
        assert_eq!(
            codex_signal(&line("event_msg", r#"{"type":"turn_aborted"}"#)),
            Some(Signal::Idle)
        );
        assert_eq!(
            codex_signal(&line("event_msg", r#"{"type":"token_count"}"#)),
            None
        );
        assert_eq!(
            codex_signal(&line("response_item", r#"{"type":"function_call_output"}"#)),
            Some(Signal::Progress)
        );
        assert_eq!(
            codex_signal(&line(
                "response_item",
                r#"{"type":"message","role":"assistant"}"#
            )),
            None
        );
        assert_eq!(codex_signal("{not json"), None);

        let now = Instant::now();
        let mut t = Tracked {
            generation: 0,
            title: "t".into(),
            pty: None,
            activity: None,
            needs_at: now,
            started: now,
            alert_at: None,
            rollout: None,
        };
        assert!(t.apply(&Signal::Working, now));
        assert!(t.apply(&Signal::Needs("Approve?".into()), now));
        assert!(
            !t.apply(&Signal::Progress, now + Duration::from_millis(200)),
            "late flush"
        );
        assert!(t.apply(&Signal::Progress, now + Duration::from_secs(2)));
        assert_eq!(t.activity, Some(Activity::Working));
        assert!(t.apply(&Signal::Done, now));
        assert!(!t.apply(&Signal::Done, now), "no second 'finished'");
    }

    #[test]
    fn rollout_reading_waits_for_whole_lines() {
        let dir = std::env::temp_dir().join(format!("ac-roll-{}", std::process::id()));
        let day = dir.join("sessions/2026/12/06");
        std::fs::create_dir_all(&day).unwrap();
        let f = day.join("rollout-2026-12-06T10-00-00-abc.jsonl");
        std::fs::write(
            &f,
            "{\"type\":\"session_meta\",\"payload\":{\"id\":\"abc\",\"cwd\":\"/p\"}}\n{\"partial",
        )
        .unwrap();
        assert!(is_rollout(&f));
        assert_eq!(find_rollout(&dir, "abc"), Some(f.clone()));
        assert_eq!(read_meta(&f), Some(("abc".into(), "/p".into())));
        let mut off = 0;
        assert_eq!(read_lines(&f, &mut off).len(), 1);
        assert!(read_lines(&f, &mut off).is_empty(), "partial line waits");
        std::fs::write(&f, format!("{}\n", std::fs::read_to_string(&f).unwrap())).unwrap();
        assert_eq!(read_lines(&f, &mut off), ["{\"partial"]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// The real path: FSEvents on a Codex home binds an unbound session by folder.
    #[test]
    fn codex_session_binds_to_its_new_rollout() {
        let root = std::fs::canonicalize(std::env::temp_dir())
            .unwrap()
            .join(format!("ac-bind-{}", std::process::id()));
        let day = root.join("home/sessions/2026/12/06");
        std::fs::create_dir_all(&day).unwrap();
        let app = tauri::test::mock_app();
        let store = store::Store::open_in_memory().unwrap();
        let project = store.add_project(root.to_str().unwrap()).unwrap();
        let s = store
            .create_session(store::NewSession {
                branch: None,
                base: None,
                base_branch: None,
                project_id: project.id,
                agent: store::Agent::Codex,
                agent_session_id: None,
                title: "t",
                cwd: "/proj",
                bypass: false,
                config: None,
            })
            .unwrap();
        app.manage(store);
        app.manage(PtyHost::new());
        app.manage(Observer::start(app.handle(), &root).unwrap());
        let obs = app.state::<Observer<tauri::test::MockRuntime>>();
        obs.track(
            s.id,
            "t".into(),
            Some(CodexSpec {
                home: root.join("home"),
                cwd: "/proj".into(),
                known_id: None,
            }),
        );
        std::thread::sleep(Duration::from_millis(300));
        // Like Codex: create the file, then append while keeping it open (FSEvents only
        // reports the creation; the appends need kqueue).
        use std::io::Write;
        let f = day.join("rollout-2026-12-06T07-00-00-019a.jsonl");
        let mut rollout = File::create(&f).unwrap();
        std::thread::sleep(Duration::from_millis(500));
        let line =
            |t: &str| format!("{{\"type\":\"event_msg\",\"payload\":{{\"type\":\"{t}\"}}}}\n");
        rollout
            .write_all(
                b"{\"type\":\"session_meta\",\"payload\":{\"id\":\"019a\",\"cwd\":\"/proj\"}}\n",
            )
            .unwrap();
        rollout.write_all(line("task_started").as_bytes()).unwrap();
        let bound = (0..30).find_map(|_| {
            std::thread::sleep(Duration::from_millis(100));
            app.state::<store::Store>()
                .session(s.id)
                .unwrap()
                .agent_session_id
        });
        assert_eq!(bound.as_deref(), Some("019a"));
        let activity = || obs.state.lock().unwrap().sessions[&s.id].activity;
        assert_eq!(activity(), Some(Activity::Working));
        rollout.write_all(line("task_complete").as_bytes()).unwrap();
        let done = (0..30).any(|_| {
            std::thread::sleep(Duration::from_millis(100));
            activity() == Some(Activity::Done)
        });
        assert!(done, "appends to the open file are seen");

        // A bell followed by task_complete was "turn complete"; one without, "needs you".
        let wait = |want: Activity| {
            (0..40).any(|_| {
                std::thread::sleep(Duration::from_millis(100));
                activity() == Some(want)
            })
        };
        rollout.write_all(line("task_started").as_bytes()).unwrap();
        assert!(wait(Activity::Working));
        obs.alert(s.id, None);
        rollout.write_all(line("task_complete").as_bytes()).unwrap();
        assert!(wait(Activity::Done));
        std::thread::sleep(ALERT_SETTLE);
        assert_eq!(
            activity(),
            Some(Activity::Done),
            "turn-complete bell is not needs-you"
        );
        rollout.write_all(line("task_started").as_bytes()).unwrap();
        assert!(wait(Activity::Working));
        obs.alert(s.id, None);
        assert!(wait(Activity::Needs), "unanswered bell is needs-you");
        drop(rollout);
        obs.shutdown();
        std::fs::remove_dir_all(root).unwrap();
    }
}
