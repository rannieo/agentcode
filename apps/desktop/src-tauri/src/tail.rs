//! Follows single files: every append to a followed file calls `on_write`.
//! macOS: kqueue, used directly, because notify can't run FSEvents and kqueue side by side.
//! Linux: inotify through notify (one watch per file, no conflict with the tree watches).

#[cfg(target_os = "linux")]
pub use inotify::Tail;
#[cfg(target_os = "macos")]
pub use kq::Tail;

#[cfg(target_os = "macos")]
mod kq {
    use std::collections::HashMap;
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::io::RawFd;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};

    pub struct Tail {
        kq: RawFd,
        files: Arc<Mutex<HashMap<RawFd, PathBuf>>>,
    }

    impl Tail {
        /// `on_write` runs on the tail thread for every write to a followed file.
        pub fn start(on_write: impl Fn(&Path) + Send + 'static) -> std::io::Result<Self> {
            // SAFETY: plain syscall.
            let kq = unsafe { libc::kqueue() };
            if kq < 0 {
                return Err(std::io::Error::last_os_error());
            }
            let files: Arc<Mutex<HashMap<RawFd, PathBuf>>> = Arc::default();
            let map = files.clone();
            std::thread::Builder::new()
                .name("file-tail".into())
                .spawn(move || {
                    // SAFETY: zeroed kevent is a valid out-buffer.
                    let mut evs: [libc::kevent; 16] = unsafe { std::mem::zeroed() };
                    loop {
                        // SAFETY: kq is ours; evs outlives the call. Blocks until a write.
                        let n = unsafe {
                            libc::kevent(
                                kq,
                                std::ptr::null(),
                                0,
                                evs.as_mut_ptr(),
                                16,
                                std::ptr::null(),
                            )
                        };
                        if n < 0 {
                            if std::io::Error::last_os_error().kind()
                                == std::io::ErrorKind::Interrupted
                            {
                                continue;
                            }
                            return;
                        }
                        for ev in &evs[..n as usize] {
                            let path = map.lock().unwrap().get(&(ev.ident as RawFd)).cloned();
                            if let Some(p) = path {
                                on_write(&p);
                            }
                        }
                    }
                })?;
            Ok(Self { kq, files })
        }

        pub fn follow(&self, path: &Path) {
            let mut files = self.files.lock().unwrap();
            if files.values().any(|p| p == path) {
                return;
            }
            let Ok(c) = CString::new(path.as_os_str().as_bytes()) else {
                return;
            };
            // SAFETY: valid C string; O_EVTONLY only watches, never blocks unmounts.
            let fd = unsafe { libc::open(c.as_ptr(), libc::O_EVTONLY) };
            if fd < 0 {
                return;
            }
            let change = libc::kevent {
                ident: fd as usize,
                filter: libc::EVFILT_VNODE,
                flags: libc::EV_ADD | libc::EV_CLEAR,
                fflags: libc::NOTE_WRITE | libc::NOTE_EXTEND,
                data: 0,
                udata: std::ptr::null_mut(),
            };
            // SAFETY: registering one change; returns at once (no wait on the tail thread).
            let ok = unsafe {
                libc::kevent(
                    self.kq,
                    &change,
                    1,
                    std::ptr::null_mut(),
                    0,
                    std::ptr::null(),
                )
            } == 0;
            if ok {
                files.insert(fd, path.into());
            } else {
                // SAFETY: our fd.
                unsafe { libc::close(fd) };
            }
        }

        /// Closing the descriptor removes its kqueue registration.
        pub fn unfollow(&self, path: &Path) {
            self.files.lock().unwrap().retain(|fd, p| {
                let keep = p != path;
                if !keep {
                    // SAFETY: our fd.
                    unsafe { libc::close(*fd) };
                }
                keep
            });
        }
    }
}

#[cfg(target_os = "linux")]
mod inotify {
    use std::path::Path;
    use std::sync::Mutex;

    use notify::{EventKind, RecursiveMode, Watcher};

    pub struct Tail {
        watcher: Mutex<notify::RecommendedWatcher>,
    }

    impl Tail {
        pub fn start(on_write: impl Fn(&Path) + Send + 'static) -> std::io::Result<Self> {
            let watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
                if let Ok(ev) = res
                    && matches!(ev.kind, EventKind::Modify(_))
                {
                    for p in &ev.paths {
                        on_write(p);
                    }
                }
            })
            .map_err(std::io::Error::other)?;
            Ok(Self {
                watcher: Mutex::new(watcher),
            })
        }

        pub fn follow(&self, path: &Path) {
            let _ = self
                .watcher
                .lock()
                .unwrap()
                .watch(path, RecursiveMode::NonRecursive);
        }

        pub fn unfollow(&self, path: &Path) {
            let _ = self.watcher.lock().unwrap().unwatch(path);
        }
    }
}
