//! PTY spawning, I/O streaming with coalescing, resize, and process-group lifecycle.
//!
//! Every session is spawned by portable-pty with `setsid()`, so the child is a
//! session + process-group leader (pgid == pid). We only ever signal pgids we
//! spawned. If the app dies without cleanup, closing the PTY master makes the
//! kernel SIGHUP the session's foreground group, so children don't outlive us.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::PathBuf;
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
/// Grace period between SIGHUP and SIGKILL.
const KILL_GRACE: Duration = Duration::from_secs(2);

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
    pub env: Vec<(String, String)>,
    pub cols: u16,
    pub rows: u16,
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
    fn is_set(&self) -> bool {
        *self.done.lock().unwrap()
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

struct Session {
    pgid: libc::pid_t,
    master: Mutex<Box<dyn MasterPty + Send>>,
    writer: Mutex<Box<dyn Write + Send>>,
    exited: Arc<ExitFlag>,
}

impl Session {
    fn signal(&self, sig: libc::c_int) {
        // Once the leader is reaped its pgid may be recycled; never signal after that.
        if !self.exited.is_set() {
            // SAFETY: plain syscall on a pgid we spawned.
            unsafe { libc::killpg(self.pgid, sig) };
        }
    }
}

#[derive(Default)]
pub struct PtyHost {
    sessions: Mutex<HashMap<SessionId, Arc<Session>>>,
    next_id: AtomicU32,
}

impl PtyHost {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn spawn(
        &self,
        opts: SpawnOpts,
        mut on_data: OnData,
        on_exit: OnExit,
    ) -> Result<SessionId> {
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
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");
        for (k, v) in &opts.env {
            cmd.env(k, v);
        }

        let mut child = pair.slave.spawn_command(cmd).map_err(pty_err)?;
        // Drop our slave fd so the reader sees EOF when the child side closes.
        drop(pair.slave);
        let pgid = child
            .process_id()
            .ok_or_else(|| pty_err("child has no pid"))? as libc::pid_t;

        let mut reader = pair.master.try_clone_reader().map_err(pty_err)?;
        let writer = pair.master.take_writer().map_err(pty_err)?;
        let exited = Arc::new(ExitFlag::default());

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
                    on_data(batch);
                }
                let _ = flushed_tx.send(());
            })?;

        // Waiter: reaps the child, lets final output flush, then reports exit.
        let exit_flag = exited.clone();
        thread::Builder::new()
            .name("pty-wait".into())
            .spawn(move || {
                let code = child.wait().map(|s| s.exit_code()).unwrap_or(u32::MAX);
                exit_flag.set();
                // Note: bounded wait so a grandchild holding the tty can't stall the exit event.
                let _ = flushed_rx.recv_timeout(Duration::from_millis(500));
                on_exit(code);
            })?;

        let id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let session = Session {
            pgid,
            master: Mutex::new(pair.master),
            writer: Mutex::new(writer),
            exited,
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

    pub fn pid(&self, id: SessionId) -> Result<u32> {
        Ok(self.get(id)?.pgid as u32)
    }

    /// SIGHUP the session's process group, SIGKILL after a grace period, and forget it.
    pub fn close(&self, id: SessionId) -> Result<()> {
        let s = self
            .sessions
            .lock()
            .unwrap()
            .remove(&id)
            .ok_or(Error::UnknownSession(id))?;
        s.signal(libc::SIGHUP);
        thread::spawn(move || {
            if !s.exited.wait_until(Instant::now() + KILL_GRACE) {
                s.signal(libc::SIGKILL);
            }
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
        for s in &all {
            if !s.exited.wait_until(deadline) {
                s.signal(libc::SIGKILL);
            }
        }
    }
}

/// PATH as the user's login + interactive shell builds it. Finder-launched apps
/// inherit launchd's bare PATH, which misses Homebrew, nvm, `~/.local/bin`, etc.
/// Returns None if the shell fails or takes longer than 5s.
pub fn login_path(shell: &str) -> Option<String> {
    const MARK: &str = "__AGENTCODE_PATH__";
    let mut child = std::process::Command::new(shell)
        .args(["-l", "-i", "-c", &format!("printf '{MARK}%s{MARK}' \"$PATH\"")])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut s = String::new();
        let _ = stdout.read_to_string(&mut s);
        let _ = tx.send(s);
    });
    // Note: waits for EOF, so an rc file that leaves a daemon holding stdout hits the timeout.
    let out = rx.recv_timeout(Duration::from_secs(5));
    if out.is_err() {
        let _ = child.kill();
    }
    let _ = child.wait();
    out.ok()?
        .split(MARK)
        .nth(1)
        .filter(|p| !p.is_empty())
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_path_reads_shell_path() {
        let p = login_path("/bin/sh").expect("sh reports a PATH");
        assert!(p.split(':').any(|d| d == "/usr/bin"), "{p}");
        assert_eq!(login_path("/nonexistent/shell"), None);
    }

    fn sh(script: &str) -> SpawnOpts {
        SpawnOpts {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), script.into()],
            cwd: std::env::temp_dir(),
            env: vec![],
            cols: 80,
            rows: 24,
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
