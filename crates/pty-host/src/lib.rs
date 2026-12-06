//! PTY spawning, I/O streaming with coalescing, resize, and process-group lifecycle.
//!
//! Every session is spawned by portable-pty with `setsid()`, so the child is a
//! session + process-group leader (pgid == pid). We only ever signal pgids we
//! spawned. The leader is reaped only once its session is dropped: until then its
//! zombie keeps the pgid from being reused, so signalling the group can never hit
//! someone else's processes. Dropping a session SIGKILLs whatever is left in its
//! group (jobs that ignored SIGHUP or outlived the leader).
//!
//! If the app dies without cleanup, the kernel SIGHUPs each session's foreground
//! group; the reaper ([`run_reaper`], see [`PtyHost::with_reaper`]) kills the rest.
//!
//! Hidden sessions (perf rule 4): while a session is hidden its output goes into a
//! bounded ring buffer instead of the sink. Showing it flushes the buffer. If the ring
//! overflowed, an empty chunk is sent first: the UI must reset the terminal, write the
//! retained tail, and nudge the size so the program repaints.

use std::collections::HashSet;
use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use portable_pty::{CommandBuilder, MasterPty, PtySize, native_pty_system};

/// Window over which PTY reads are coalesced into one outbound batch.
/// Small enough to be invisible for keystroke echo, big enough to collapse floods.
const COALESCE_WINDOW: Duration = Duration::from_millis(4);
const MAX_BATCH: usize = 256 * 1024;
/// Output kept per hidden session before the oldest bytes are dropped.
pub const RING_CAP: usize = 4 * 1024 * 1024;
/// Grace period between SIGHUP and SIGKILL.
const KILL_GRACE: Duration = Duration::from_secs(2);
/// After a leader exits, how long the rest of its group gets before SIGKILL.
const SETTLE: Duration = Duration::from_millis(200);

pub type SessionId = u32;
pub type OnData = Box<dyn FnMut(Vec<u8>) + Send>;
pub type OnExit = Box<dyn FnOnce(u32) + Send>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("pty: {0}")]
    Pty(String),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("unknown session {0}")]
    UnknownSession(SessionId),
}

pub type Result<T> = std::result::Result<T, Error>;

fn pty_err(e: impl std::fmt::Display) -> Error {
    Error::Pty(e.to_string())
}

pub struct SpawnOpts {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    /// The child's complete environment. Nothing is inherited from this process.
    pub env: Vec<(String, String)>,
    pub cols: u16,
    pub rows: u16,
    /// Called for each terminal alert the child raises, visible or not.
    pub on_notify: Option<Box<dyn FnMut(Alert) + Send>>,
}

/// A program asking for attention the way terminals understand.
#[derive(Debug, PartialEq)]
pub enum Alert {
    /// A bare BEL.
    Bell,
    /// `ESC ] 9 ; text` (iTerm2-style notification).
    Notify(String),
}

/// Finds alerts in a byte stream split at arbitrary points: bare BELs, and OSC 9 text
/// (minus ConEmu's `9;4;...` progress reports, which share the number). A BEL that ends
/// another string (window title, DCS, APC) is not an alert.
#[derive(Default)]
pub struct AlertScanner {
    state: ScanState,
    body: Vec<u8>,
}

#[derive(Default, Clone, Copy, PartialEq)]
enum ScanState {
    #[default]
    Ground,
    Esc,
    Osc,
    Osc9,
    Body,
    BodyEsc,
    /// Inside a string we don't read; skip to its BEL or ST.
    Other,
    OtherEsc,
}

const OSC_MAX: usize = 4096;

impl AlertScanner {
    pub fn feed(&mut self, bytes: &[u8], out: &mut Vec<Alert>) {
        use ScanState::*;
        for &b in bytes {
            self.state = match (self.state, b) {
                (Ground, 0x07) => {
                    out.push(Alert::Bell);
                    Ground
                }
                (Esc, b']') => Osc,
                (Esc, b'P' | b'_' | b'^' | b'X') => Other,
                (Osc, b'9') => Osc9,
                (Osc9, b';') => {
                    self.body.clear();
                    Body
                }
                (Osc | Osc9 | Other, 0x07) => Ground,
                (Osc | Osc9 | Other, 0x1b) => OtherEsc,
                (Osc | Osc9 | Other, _) => Other,
                (OtherEsc, b'\\') => Ground,
                (OtherEsc, _) => Other,
                (Body, 0x07) => {
                    self.finish(out);
                    Ground
                }
                (Body, 0x1b) => BodyEsc,
                (BodyEsc, b'\\') => {
                    self.finish(out);
                    Ground
                }
                (Body, _) if self.body.len() < OSC_MAX => {
                    self.body.push(b);
                    Body
                }
                (Body, _) => Body, // Note: overlong text is truncated, not dropped
                (_, 0x1b) => Esc,
                _ => Ground,
            };
        }
    }

    fn finish(&mut self, out: &mut Vec<Alert>) {
        if !self.body.starts_with(b"4;") {
            out.push(Alert::Notify(
                String::from_utf8_lossy(&self.body).into_owned(),
            ));
        }
        self.body.clear();
    }
}

#[derive(Default)]
struct ExitFlag {
    done: Mutex<bool>,
    cv: Condvar,
}

impl ExitFlag {
    fn set(&self) {
        *self.done.lock().unwrap() = true;
        self.cv.notify_all();
    }
    /// Returns true if exited before `deadline`.
    fn wait_until(&self, deadline: Instant) -> bool {
        let mut done = self.done.lock().unwrap();
        while !*done {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            done = self.cv.wait_timeout(done, deadline - now).unwrap().0;
        }
        true
    }
}

/// Where a session's output goes: straight to the sink when visible, else into the ring.
struct Output {
    sink: OnData,
    visible: bool,
    ring: VecDeque<u8>,
    overflowed: bool,
}

impl Output {
    fn push(&mut self, batch: Vec<u8>) {
        if self.visible {
            return (self.sink)(batch);
        }
        self.ring.extend(batch);
        if self.ring.len() > RING_CAP {
            let excess = self.ring.len() - RING_CAP;
            self.ring.drain(..excess);
            self.overflowed = true;
        }
    }

    fn set_visible(&mut self, visible: bool) {
        if visible && !self.visible {
            if std::mem::take(&mut self.overflowed) {
                (self.sink)(Vec::new()); // reset marker
            }
            // Replacing (not draining) frees the ring's allocation.
            let ring = std::mem::take(&mut self.ring);
            if !ring.is_empty() {
                (self.sink)(ring.into());
            }
        }
        self.visible = visible;
    }
}

struct Session {
    pgid: libc::pid_t,
    output: Arc<Mutex<Output>>,
    master: Mutex<Box<dyn MasterPty + Send>>,
    writer: Mutex<Box<dyn Write + Send>>,
    /// The leader has exited (it stays unreaped until this session is dropped).
    exited: Arc<ExitFlag>,
    reaper: Option<Arc<ReaperLink>>,
    /// Dropped with the session: tells the waiter it may reap the leader now.
    _release: mpsc::Sender<()>,
}

impl Session {
    fn signal(&self, sig: libc::c_int) {
        // SAFETY: plain syscall on a pgid we spawned. The leader isn't reaped while this
        // session exists (see module docs), so the pgid can't belong to anyone else.
        unsafe { libc::killpg(self.pgid, sig) };
    }
}

impl Drop for Session {
    /// The session is gone: nothing in its group may outlive it.
    fn drop(&mut self) {
        self.signal(libc::SIGKILL);
        if let Some(r) = &self.reaper {
            r.send(&format!("-{}", self.pgid));
        }
        // `_release` drops after this, letting the waiter reap the leader.
    }
}

/// The app's side of the reaper: started with the first session, told each pgid.
struct ReaperLink {
    cmd: Mutex<Option<Command>>,
    stdin: Mutex<Option<ChildStdin>>,
}

impl ReaperLink {
    fn send(&self, line: &str) {
        let mut stdin = self.stdin.lock().unwrap();
        if stdin.is_none()
            && let Some(mut cmd) = self.cmd.lock().unwrap().take()
        {
            // Own process group, so signals aimed at the app's group don't take it down.
            use std::os::unix::process::CommandExt;
            let child = cmd
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .process_group(0)
                .spawn();
            *stdin = child.ok().and_then(|mut c| c.stdin.take());
        }
        // The pipe is close-on-exec, so sessions never hold it open: EOF means we're gone.
        if let Some(w) = stdin.as_mut()
            && writeln!(w, "{line}").and_then(|()| w.flush()).is_err()
        {
            *stdin = None;
        }
    }
}

/// The reaper process's main loop. Reads `+<pgid>` / `-<pgid>` lines until EOF, which
/// means the app is gone (quit, crash or SIGKILL), then SIGHUPs and SIGKILLs every group
/// still listed. Blocks on the read; costs nothing while the app runs.
pub fn run_reaper(input: impl Read) {
    // SAFETY: setting signal dispositions at process start.
    unsafe {
        libc::signal(libc::SIGHUP, libc::SIG_IGN);
        libc::signal(libc::SIGINT, libc::SIG_IGN);
    }
    let mut live = HashSet::new();
    for line in BufReader::new(input).lines() {
        let Ok(line) = line else { break };
        let (op, n) = line.split_at(line.len().min(1));
        match (op, n.parse::<libc::pid_t>()) {
            ("+", Ok(g)) if g > 1 => {
                live.insert(g);
            }
            ("-", Ok(g)) => {
                live.remove(&g);
            }
            _ => {}
        }
    }
    if live.is_empty() {
        return;
    }
    for &g in &live {
        // SAFETY: plain syscalls on pgids the app spawned and never released.
        unsafe { libc::killpg(g, libc::SIGHUP) };
    }
    // Note: the app's zombies were reaped when it died, so a group emptied by the HUP
    // could in theory be reused within this window; 500 ms makes that vanishingly rare.
    thread::sleep(Duration::from_millis(500));
    for &g in &live {
        unsafe { libc::killpg(g, libc::SIGKILL) };
    }
}

/// Waits for `pid` to exit without reaping it (its zombie keeps the pgid reserved).
fn wait_keep_zombie(pid: libc::pid_t) -> u32 {
    // SAFETY: zeroed siginfo_t is a valid out-parameter for waitid.
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    loop {
        let r = unsafe {
            libc::waitid(
                libc::P_PID,
                pid as libc::id_t,
                &mut info,
                libc::WEXITED | libc::WNOWAIT,
            )
        };
        if r == 0 {
            break;
        }
        if std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            return u32::MAX;
        }
    }
    if info.si_code != libc::CLD_EXITED {
        return 1; // killed by a signal, as portable-pty reports it
    }
    #[cfg(target_os = "linux")]
    let status = unsafe { info.si_status() };
    #[cfg(not(target_os = "linux"))]
    let status = info.si_status;
    status as u32
}

#[derive(Default)]
pub struct PtyHost {
    sessions: Mutex<HashMap<SessionId, Arc<Session>>>,
    next_id: AtomicU32,
    reaper: Option<Arc<ReaperLink>>,
}

impl PtyHost {
    pub fn new() -> Self {
        Self::default()
    }

    /// Like [`new`](Self::new), plus crash safety: `reaper` (a command that runs
    /// [`run_reaper`] on its stdin, e.g. this executable with a flag) is started with the
    /// first session and kills every session's group if this process dies.
    pub fn with_reaper(reaper: Command) -> Self {
        Self {
            reaper: Some(Arc::new(ReaperLink {
                cmd: Mutex::new(Some(reaper)),
                stdin: Mutex::new(None),
            })),
            ..Self::default()
        }
    }

    pub fn spawn(&self, opts: SpawnOpts, on_data: OnData, on_exit: OnExit) -> Result<SessionId> {
        let pair = native_pty_system()
            .openpty(PtySize {
                rows: opts.rows,
                cols: opts.cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(pty_err)?;

        let mut cmd = CommandBuilder::new(&opts.program);
        cmd.args(&opts.args);
        cmd.cwd(&opts.cwd);
        cmd.env_clear();
        for (k, v) in &opts.env {
            cmd.env(k, v);
        }
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");

        let mut child = pair.slave.spawn_command(cmd).map_err(pty_err)?;
        // Drop our slave fd so the reader sees EOF when the child side closes.
        drop(pair.slave);
        let pgid = child
            .process_id()
            .ok_or_else(|| pty_err("child has no pid"))? as libc::pid_t;

        let mut reader = pair.master.try_clone_reader().map_err(pty_err)?;
        let writer = pair.master.take_writer().map_err(pty_err)?;
        let exited = Arc::new(ExitFlag::default());
        let output = Arc::new(Mutex::new(Output {
            sink: on_data,
            visible: true,
            ring: VecDeque::new(),
            overflowed: false,
        }));

        // Reader: blocking reads, bounded queue gives backpressure to the child.
        let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(64);
        thread::Builder::new()
            .name("pty-read".into())
            .spawn(move || {
                let mut buf = vec![0u8; 64 * 1024];
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) | Err(_) => break, // EOF or EIO once the child side closes
                        Ok(n) => {
                            if tx.send(buf[..n].to_vec()).is_err() {
                                break;
                            }
                        }
                    }
                }
            })?;

        // Batcher: wakes only when data arrives (no polling), then coalesces briefly.
        let (flushed_tx, flushed_rx) = mpsc::channel::<()>();
        let out = output.clone();
        let mut on_notify = opts.on_notify;
        let mut scan = AlertScanner::default();
        thread::Builder::new()
            .name("pty-batch".into())
            .spawn(move || {
                while let Ok(first) = rx.recv() {
                    let mut batch = first;
                    let deadline = Instant::now() + COALESCE_WINDOW;
                    while batch.len() < MAX_BATCH {
                        let left = deadline.saturating_duration_since(Instant::now());
                        match rx.recv_timeout(left) {
                            Ok(more) => batch.extend_from_slice(&more),
                            Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => {
                                break;
                            }
                        }
                    }
                    if let Some(f) = on_notify.as_mut() {
                        let mut found = Vec::new();
                        scan.feed(&batch, &mut found);
                        found.into_iter().for_each(&mut *f);
                    }
                    out.lock().unwrap().push(batch);
                }
                let _ = flushed_tx.send(());
            })?;

        // Waiter: notices the leader's exit (without reaping), lets final output flush,
        // reports it, then reaps once the session is dropped.
        let exit_flag = exited.clone();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        thread::Builder::new()
            .name("pty-wait".into())
            .spawn(move || {
                let code = wait_keep_zombie(pgid);
                exit_flag.set();
                // Note: bounded wait so a grandchild holding the tty can't stall the exit event.
                let _ = flushed_rx.recv_timeout(Duration::from_millis(500));
                on_exit(code);
                let _ = release_rx.recv(); // errors once the session is dropped
                let _ = child.wait();
            })?;
        if let Some(r) = &self.reaper {
            r.send(&format!("+{pgid}"));
        }

        let id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let session = Session {
            pgid,
            output,
            master: Mutex::new(pair.master),
            writer: Mutex::new(writer),
            exited,
            reaper: self.reaper.clone(),
            _release: release_tx,
        };
        self.sessions.lock().unwrap().insert(id, Arc::new(session));
        Ok(id)
    }

    fn get(&self, id: SessionId) -> Result<Arc<Session>> {
        self.sessions
            .lock()
            .unwrap()
            .get(&id)
            .cloned()
            .ok_or(Error::UnknownSession(id))
    }

    pub fn write(&self, id: SessionId, data: &[u8]) -> Result<()> {
        let s = self.get(id)?;
        let mut w = s.writer.lock().unwrap();
        w.write_all(data)?;
        w.flush()?;
        Ok(())
    }

    pub fn resize(&self, id: SessionId, cols: u16, rows: u16) -> Result<()> {
        let s = self.get(id)?;
        let m = s.master.lock().unwrap();
        m.resize(PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(pty_err)
    }

    /// Hidden sessions buffer output (see module docs); showing one flushes it.
    pub fn set_visible(&self, id: SessionId, visible: bool) -> Result<()> {
        self.get(id)?.output.lock().unwrap().set_visible(visible);
        Ok(())
    }

    /// False while the UI has the session hidden (its output is being buffered).
    pub fn is_visible(&self, id: SessionId) -> bool {
        self.get(id).is_ok_and(|s| s.output.lock().unwrap().visible)
    }

    pub fn pid(&self, id: SessionId) -> Result<u32> {
        Ok(self.get(id)?.pgid as u32)
    }

    /// SIGHUP the session's process group and forget it. Once the leader has exited
    /// (or after a grace period) the session is dropped, which SIGKILLs what's left.
    pub fn close(&self, id: SessionId) -> Result<()> {
        let s = self
            .sessions
            .lock()
            .unwrap()
            .remove(&id)
            .ok_or(Error::UnknownSession(id))?;
        s.signal(libc::SIGHUP);
        thread::spawn(move || {
            if s.exited.wait_until(Instant::now() + KILL_GRACE) {
                thread::sleep(SETTLE);
            }
            drop(s);
        });
        Ok(())
    }

    /// Synchronous shutdown for app exit: SIGHUP everything, wait up to `grace`, SIGKILL stragglers.
    pub fn close_all(&self, grace: Duration) {
        let all: Vec<_> = self
            .sessions
            .lock()
            .unwrap()
            .drain()
            .map(|(_, s)| s)
            .collect();
        for s in &all {
            s.signal(libc::SIGHUP);
        }
        let deadline = Instant::now() + grace;
        if all.iter().all(|s| s.exited.wait_until(deadline)) {
            thread::sleep(SETTLE.min(grace));
        }
        drop(all); // SIGKILLs every group (see `Drop for Session`)
    }
}

/// The environment a new terminal window would get: what the user's login +
/// interactive shell exports, started from only `base` (HOME, USER, ...), so nothing
/// from whoever launched this app leaks through: launchd's bare PATH for Finder
/// launches, or a parent agent's session markers. Drops per-shell noise (`_`, SHLVL,
/// PWD, OLDPWD, TERM). None if the shell fails, takes over 5s, or reports no PATH.
pub fn login_env(shell: &str, base: &[(String, String)]) -> Option<Vec<(String, String)>> {
    const MARK: &str = "__AGENTCODE_ENV__";
    let mut child = std::process::Command::new(shell)
        .args([
            "-l",
            "-i",
            "-c",
            &format!("printf '{MARK}'; /usr/bin/env -0; printf '{MARK}'"),
        ])
        .env_clear()
        .envs(base.iter().map(|(k, v)| (k, v)))
        .env("TERM", "xterm-256color")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut b = Vec::new();
        let _ = stdout.read_to_end(&mut b);
        let _ = tx.send(b);
    });
    // Note: waits for EOF, so an rc file that leaves a daemon holding stdout hits the timeout.
    let out = rx.recv_timeout(Duration::from_secs(5));
    if out.is_err() {
        let _ = child.kill();
    }
    let _ = child.wait();
    let out = String::from_utf8_lossy(&out.ok()?).into_owned();
    let env: Vec<(String, String)> = out
        .split(MARK)
        .nth(1)?
        .split('\0')
        .filter_map(|kv| kv.split_once('='))
        .filter(|(k, _)| !k.is_empty() && !matches!(*k, "_" | "SHLVL" | "PWD" | "OLDPWD" | "TERM"))
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
    env.iter().any(|(k, _)| k == "PATH").then_some(env)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alerts_found_across_chunk_splits() {
        let stream = b"a\x1b]9;Approval requested: ls\x07b\x1b]9;4;1;50\x07\x1b]0;title\x07\x07\x1bPq\x07\x1b\\\x1b]9;two\x1b\\";
        for split in 0..stream.len() {
            let mut sc = AlertScanner::default();
            let mut out = Vec::new();
            sc.feed(&stream[..split], &mut out);
            sc.feed(&stream[split..], &mut out);
            assert_eq!(
                out,
                [
                    Alert::Notify("Approval requested: ls".into()),
                    Alert::Bell, // the bare one after the title, not the title's terminator
                    Alert::Notify("two".into())
                ],
                "split at {split}"
            );
        }
    }

    #[test]
    fn notify_callback_sees_output_while_hidden() {
        let host = PtyHost::new();
        let (tx, rx) = mpsc::channel();
        let mut opts = sh(r"sleep 0.2; printf '\033]9;needs you\007'");
        opts.on_notify = Some(Box::new(move |t| {
            let _ = tx.send(t);
        }));
        let (id, _) = run(&host, opts);
        host.set_visible(id, false).unwrap();
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            Alert::Notify("needs you".into())
        );
    }

    #[test]
    fn login_env_comes_from_a_clean_shell() {
        let base = vec![("HOME".to_owned(), "/tmp/agentcode-home".to_owned())];
        let env = login_env("/bin/sh", &base).expect("sh reports an env");
        let get = |k: &str| env.iter().find(|(x, _)| x == k).map(|(_, v)| v.as_str());
        assert!(get("PATH").unwrap().split(':').any(|d| d == "/usr/bin"));
        assert_eq!(get("HOME"), Some("/tmp/agentcode-home"));
        // cargo sets CARGO_PKG_* on this test process; a clean shell must not see them.
        assert!(!env.iter().any(|(k, _)| k.starts_with("CARGO")), "{env:?}");
        assert_eq!(login_env("/nonexistent/shell", &base), None);
    }

    #[test]
    fn child_env_is_exactly_opts_env() {
        let host = PtyHost::new();
        let mut opts = sh(r#"printf '%s|%s|%s' "${CARGO_PKG_NAME-none}" "$AC_X" "$TERM""#);
        opts.env = vec![("AC_X".into(), "1".into())];
        let (_, (out, exit)) = run(&host, opts);
        exit.recv_timeout(Duration::from_secs(5)).unwrap();
        let s = String::from_utf8_lossy(&out.lock().unwrap().0).into_owned();
        assert!(s.contains("none|1|xterm-256color"), "{s:?}");
    }

    fn sh(script: &str) -> SpawnOpts {
        SpawnOpts {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), script.into()],
            cwd: std::env::temp_dir(),
            env: std::env::vars().collect(),
            cols: 80,
            rows: 24,
            on_notify: None,
        }
    }

    type Collected = (Arc<Mutex<(Vec<u8>, usize)>>, mpsc::Receiver<u32>);

    fn run(host: &PtyHost, opts: SpawnOpts) -> (SessionId, Collected) {
        let out = Arc::new(Mutex::new((Vec::new(), 0usize)));
        let o = out.clone();
        let (etx, erx) = mpsc::channel();
        let id = host
            .spawn(
                opts,
                Box::new(move |b| {
                    let mut g = o.lock().unwrap();
                    g.0.extend_from_slice(&b);
                    g.1 += 1;
                }),
                Box::new(move |c| {
                    let _ = etx.send(c);
                }),
            )
            .unwrap();
        (id, (out, erx))
    }

    #[test]
    fn streams_output_and_exit_code() {
        let host = PtyHost::new();
        let (_, (out, exit)) = run(&host, sh("printf hello; exit 3"));
        assert_eq!(exit.recv_timeout(Duration::from_secs(5)).unwrap(), 3);
        assert!(String::from_utf8_lossy(&out.lock().unwrap().0).contains("hello"));
    }

    #[test]
    fn input_reaches_child() {
        let host = PtyHost::new();
        let (id, (out, exit)) = run(&host, sh("read x; echo \"got:$((x*7))\""));
        host.write(id, b"6\n").unwrap();
        exit.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(String::from_utf8_lossy(&out.lock().unwrap().0).contains("got:42"));
    }

    #[test]
    fn coalesces_tiny_writes_without_loss() {
        let host = PtyHost::new();
        let (_, (out, exit)) = run(
            &host,
            sh("i=0; while [ $i -lt 3000 ]; do printf x; i=$((i+1)); done"),
        );
        exit.recv_timeout(Duration::from_secs(10)).unwrap();
        let g = out.lock().unwrap();
        assert_eq!(g.0.iter().filter(|&&b| b == b'x').count(), 3000);
        assert!(
            g.1 < 300,
            "expected coalescing, got {} batches for 3000 writes",
            g.1
        );
    }

    /// Spawns hidden-from-the-start-ish: hides right after spawn, before the child writes.
    fn run_hidden(host: &PtyHost, script: &str) -> (SessionId, Arc<Mutex<Vec<Vec<u8>>>>) {
        let chunks = Arc::new(Mutex::new(Vec::new()));
        let c = chunks.clone();
        let (etx, erx) = mpsc::channel();
        let id = host
            .spawn(
                sh(&format!("sleep 0.3; {script}")),
                Box::new(move |b| c.lock().unwrap().push(b)),
                Box::new(move |code| {
                    let _ = etx.send(code);
                }),
            )
            .unwrap();
        host.set_visible(id, false).unwrap();
        erx.recv_timeout(Duration::from_secs(20)).unwrap();
        (id, chunks)
    }

    #[test]
    fn hidden_output_is_held_then_flushed() {
        let host = PtyHost::new();
        let (id, chunks) = run_hidden(&host, "printf hidden-bytes");
        assert!(
            chunks.lock().unwrap().is_empty(),
            "hidden output reached the sink"
        );
        host.set_visible(id, true).unwrap();
        let all: Vec<u8> = chunks.lock().unwrap().concat();
        assert!(String::from_utf8_lossy(&all).contains("hidden-bytes"));
        assert!(
            chunks.lock().unwrap().iter().all(|c| !c.is_empty()),
            "no reset marker without overflow"
        );
    }

    #[test]
    fn overflow_sends_reset_marker_then_newest_tail() {
        let host = PtyHost::new();
        let n = RING_CAP + RING_CAP / 2;
        let (id, chunks) = run_hidden(
            &host,
            &format!("head -c {n} /dev/zero | tr '\\0' x; printf END"),
        );
        host.set_visible(id, true).unwrap();
        let chunks = chunks.lock().unwrap();
        assert!(chunks[0].is_empty(), "first chunk must be the reset marker");
        let tail: Vec<u8> = chunks[1..].concat();
        assert_eq!(tail.len(), RING_CAP);
        assert!(tail.ends_with(b"END"), "ring must keep the newest bytes");
    }

    #[test]
    fn close_kills_whole_process_group() {
        let host = PtyHost::new();
        // Background job shares the leader's pgid (no job control in `sh -c`).
        let (id, (out, exit)) = run(&host, sh("sleep 60 & echo \"bg:$!\"; wait"));
        let bg = {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let s = String::from_utf8_lossy(&out.lock().unwrap().0).to_string();
                if let Some(p) = s
                    .split("bg:")
                    .nth(1)
                    .and_then(|r| r.split_whitespace().next()?.parse::<i32>().ok())
                {
                    break p;
                }
                assert!(Instant::now() < deadline, "no bg pid");
                thread::sleep(Duration::from_millis(10));
            }
        };
        let leader = host.pid(id).unwrap() as i32;
        assert_eq!(
            unsafe { libc::getpgid(bg) },
            leader,
            "bg job must share the session pgid"
        );
        host.close(id).unwrap();
        exit.recv_timeout(Duration::from_secs(5)).unwrap();
        // The orphaned sleep gets reaped by launchd shortly after it dies.
        let deadline = Instant::now() + Duration::from_secs(3);
        while unsafe { libc::kill(bg, 0) } == 0 {
            assert!(
                Instant::now() < deadline,
                "background child {bg} survived close()"
            );
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// Output so far, once it contains `key:<pid>`.
    fn pid_from(out: &Arc<Mutex<(Vec<u8>, usize)>>, key: &str) -> i32 {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let s = String::from_utf8_lossy(&out.lock().unwrap().0).to_string();
            if let Some(p) = s
                .split(&format!("{key}:"))
                .nth(1)
                .and_then(|r| r.split_whitespace().next()?.parse::<i32>().ok())
            {
                return p;
            }
            assert!(Instant::now() < deadline, "no {key} pid in {s:?}");
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn assert_gone(pid: i32, what: &str) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while unsafe { libc::kill(pid, 0) } == 0 {
            assert!(Instant::now() < deadline, "{what} ({pid}) survived");
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// A job that ignores SIGHUP, under a leader that exits on it (what `nohup`, MCP
    /// servers and daemons look like to us).
    const STUBBORN: &str = "(trap '' HUP; exec sleep 60) & echo \"bg:$!\"; exec sleep 60";

    #[test]
    fn close_kills_jobs_that_ignore_hup() {
        let host = PtyHost::new();
        let (id, (out, exit)) = run(&host, sh(STUBBORN));
        let bg = pid_from(&out, "bg");
        host.close(id).unwrap();
        exit.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_gone(bg, "HUP-ignoring job after close()");
    }

    #[test]
    fn close_all_kills_jobs_that_ignore_hup() {
        let host = PtyHost::new();
        let (_, (out, _)) = run(&host, sh(STUBBORN));
        let bg = pid_from(&out, "bg");
        host.close_all(Duration::from_millis(500));
        assert_gone(bg, "HUP-ignoring job after close_all()");
    }

    /// Stand-in app for `reaper_cleans_up_after_a_crash`; runs only when that test asks.
    #[test]
    #[ignore = "helper process"]
    fn standin_app() {
        if std::env::var("PTY_HOST_ROLE").as_deref() != Ok("app") {
            return;
        }
        let mut reaper = Command::new(std::env::current_exe().unwrap());
        reaper
            .args([
                "--exact",
                "tests::standin_reaper",
                "--ignored",
                "--nocapture",
            ])
            .env("PTY_HOST_ROLE", "reaper");
        let host = PtyHost::with_reaper(reaper);
        let (_, (out, _)) = run(&host, sh(STUBBORN));
        println!("bg={}", pid_from(&out, "bg"));
        thread::sleep(Duration::from_secs(60)); // the test SIGKILLs us
    }

    #[test]
    #[ignore = "helper process"]
    fn standin_reaper() {
        if std::env::var("PTY_HOST_ROLE").as_deref() == Ok("reaper") {
            run_reaper(std::io::stdin());
        }
    }

    #[test]
    fn reaper_cleans_up_after_a_crash() {
        let mut app = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "tests::standin_app", "--ignored", "--nocapture"])
            .env("PTY_HOST_ROLE", "app")
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let bg = BufReader::new(app.stdout.take().unwrap())
            .lines()
            .find_map(|l| l.ok()?.strip_prefix("bg=")?.parse::<i32>().ok())
            .expect("stand-in app reported no job");
        app.kill().unwrap(); // SIGKILL: no cleanup code runs in the app
        app.wait().unwrap();
        assert_gone(bg, "HUP-ignoring job after the app was killed");
    }

    #[test]
    fn close_all_reaps_everything() {
        let host = PtyHost::new();
        let exits: Vec<_> = (0..3)
            .map(|_| run(&host, sh("trap '' HUP; sleep 60")).1.1)
            .collect();
        host.close_all(Duration::from_millis(300)); // HUP ignored -> must escalate to KILL
        for e in exits {
            e.recv_timeout(Duration::from_secs(5)).unwrap();
        }
    }
}
