//! Event-driven watcher for the user's interface language preference (`ui.toml`).
//!
//! Uses Linux `inotify` on `$XDG_CONFIG_HOME/shisa` (or `$XDG_CONFIG_HOME`
//! until the `shisa` directory exists) so atomic renames of `ui.toml` reach
//! the coordinator immediately without a 2-second polling loop. Falls back to
//! a low-frequency check if `inotify` cannot be initialized.

use shisa_core::i18n::{self, Language};
use std::ffi::CString;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::thread::{self, JoinHandle};
use std::time::Duration;
use tracing::debug;

/// Fallback check interval when `inotify` cannot watch the config directory.
const FALLBACK_INTERVAL_MS: i32 = 10_000;
/// Bounded wait when watching a parent directory or waiting for shutdown.
const WATCH_IDLE_MS: i32 = 60_000;

/// Background watcher that stops cleanly when dropped.
pub(crate) struct UiWatcher {
    stop_tx: OwnedFd,
    handle: Option<JoinHandle<()>>,
}

impl UiWatcher {
    pub(crate) fn start(on_change: impl FnMut(Language) + Send + 'static) -> Option<Self> {
        let config_home = default_config_home();
        Self::start_with(config_home, i18n::current, on_change)
    }

    pub(crate) fn start_with(
        config_home: Option<PathBuf>,
        read_language: impl Fn() -> Language + Send + 'static,
        mut on_change: impl FnMut(Language) + Send + 'static,
    ) -> Option<Self> {
        let (stop_rx, stop_tx) = create_pipe()?;
        let handle = thread::Builder::new()
            .name("ui-config".into())
            .spawn(move || {
                watch_loop(config_home, stop_rx, read_language, &mut on_change);
            })
            .ok()?;
        Some(Self {
            stop_tx,
            handle: Some(handle),
        })
    }
}

impl Drop for UiWatcher {
    fn drop(&mut self) {
        let byte: u8 = 1;
        // SAFETY: `stop_tx` is a valid open write-end pipe fd owned by `self`.
        let _ = unsafe { libc::write(self.stop_tx.as_raw_fd(), (&raw const byte).cast(), 1) };
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn default_config_home() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|home| home.is_absolute())
                .map(|home| home.join(".config"))
        })
}

fn create_pipe() -> Option<(OwnedFd, OwnedFd)> {
    let mut fds = [-1i32; 2];
    // SAFETY: `fds` points to a valid two-element array; pipe2 initializes both
    // descriptors on success.
    let rc = unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) };
    if rc != 0 {
        return None;
    }
    // SAFETY: `pipe2` returned 0, so both descriptors are newly created and owned here.
    unsafe { Some((OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1]))) }
}

fn create_inotify() -> Option<OwnedFd> {
    // SAFETY: `inotify_init1` takes only flags and returns a new fd or -1.
    let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK) };
    if fd < 0 {
        return None;
    }
    // SAFETY: `fd >= 0` is a valid newly created inotify descriptor owned here.
    Some(unsafe { OwnedFd::from_raw_fd(fd) })
}

struct ActiveWatch {
    wd: i32,
    watching_shisa_dir: bool,
}

fn add_watch(inotify_fd: i32, path: &Path, mask: u32) -> Option<i32> {
    let c_path = CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: `inotify_fd` is a valid inotify descriptor and `c_path` is NUL-terminated.
    let wd = unsafe { libc::inotify_add_watch(inotify_fd, c_path.as_ptr(), mask) };
    (wd >= 0).then_some(wd)
}

fn remove_watch(inotify_fd: i32, wd: i32) {
    // SAFETY: `inotify_fd` is a valid inotify descriptor; ignoring errors handles
    // watches already removed by the kernel when a directory was deleted.
    let _ = unsafe { libc::inotify_rm_watch(inotify_fd, wd) };
}

fn arm_watch(inotify_fd: i32, config_home: &Path) -> Option<ActiveWatch> {
    let shisa_dir = config_home.join("shisa");
    let shisa_mask = libc::IN_CLOSE_WRITE
        | libc::IN_MOVED_TO
        | libc::IN_CREATE
        | libc::IN_DELETE
        | libc::IN_DELETE_SELF
        | libc::IN_MOVE_SELF
        | libc::IN_ATTRIB;
    if let Some(wd) = add_watch(inotify_fd, &shisa_dir, shisa_mask) {
        return Some(ActiveWatch {
            wd,
            watching_shisa_dir: true,
        });
    }
    let parent_mask =
        libc::IN_CREATE | libc::IN_MOVED_TO | libc::IN_DELETE_SELF | libc::IN_MOVE_SELF;
    let wd = add_watch(inotify_fd, config_home, parent_mask)?;
    Some(ActiveWatch {
        wd,
        watching_shisa_dir: false,
    })
}

fn drain_inotify(inotify_fd: i32) -> bool {
    let mut buf = [0u8; 4096];
    let mut saw_event = false;
    loop {
        // SAFETY: `inotify_fd` is non-blocking and `buf` is valid writable memory.
        let n = unsafe { libc::read(inotify_fd, buf.as_mut_ptr().cast(), buf.len()) };
        if n > 0 {
            saw_event = true;
            continue;
        }
        break;
    }
    saw_event
}

fn watch_loop(
    config_home: Option<PathBuf>,
    stop_rx: OwnedFd,
    read_language: impl Fn() -> Language,
    on_change: &mut impl FnMut(Language),
) {
    let mut shown = read_language();
    let inotify = create_inotify();
    if inotify.is_none() {
        debug!("ui-config: inotify unavailable, using low-frequency fallback");
    }
    let mut watch: Option<ActiveWatch> = inotify
        .as_ref()
        .zip(config_home.as_deref())
        .and_then(|(fd, home)| arm_watch(fd.as_raw_fd(), home));

    loop {
        let timeout_ms = if watch.is_some() {
            WATCH_IDLE_MS
        } else {
            FALLBACK_INTERVAL_MS
        };

        let mut poll_fds = [
            libc::pollfd {
                fd: stop_rx.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: inotify.as_ref().map_or(-1, AsRawFd::as_raw_fd),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        let nfds = if inotify.is_some() { 2 } else { 1 };
        // SAFETY: `poll_fds` has at least `nfds` valid initialized `pollfd` entries.
        let ready = unsafe { libc::poll(poll_fds.as_mut_ptr(), nfds, timeout_ms) };
        if ready < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            thread::sleep(Duration::from_millis(250));
            continue;
        }
        if poll_fds[0].revents != 0 {
            return;
        }
        if nfds == 2 && poll_fds[1].revents != 0 {
            let fd = inotify.as_ref().unwrap().as_raw_fd();
            let _ = drain_inotify(fd);
            if let Some(home) = config_home.as_deref() {
                let needs_rearm = match &watch {
                    None => true,
                    Some(active) if !active.watching_shisa_dir => home.join("shisa").is_dir(),
                    Some(_) => !home.join("shisa").is_dir(),
                };
                if needs_rearm {
                    if let Some(old) = watch.take() {
                        remove_watch(fd, old.wd);
                    }
                    watch = arm_watch(fd, home);
                }
            }
        } else if watch.is_none()
            && let (Some(fd), Some(home)) = (inotify.as_ref(), config_home.as_deref())
        {
            watch = arm_watch(fd.as_raw_fd(), home);
        }

        let current = read_language();
        if current != shown {
            shown = current;
            on_change(current);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::mpsc;

    #[test]
    fn inotify_detects_atomic_rename_even_when_shisa_dir_starts_absent() {
        let root = tempfile::tempdir().unwrap();
        let config_home = root.path().to_path_buf();
        let read_home = config_home.clone();
        let (tx, rx) = mpsc::channel();
        let _watcher = UiWatcher::start_with(
            Some(config_home.clone()),
            move || i18n::saved(&read_home).unwrap_or(Language::En),
            move |lang| {
                let _ = tx.send(lang);
            },
        )
        .expect("watcher started");

        // Give the watcher thread a brief moment to register the parent directory watch.
        thread::sleep(Duration::from_millis(50));

        // Create `shisa` directory and atomically rename `ui.toml` into place.
        let dir = config_home.join("shisa");
        fs::create_dir_all(&dir).unwrap();
        let temp = dir.join(".ui.toml.new");
        fs::write(&temp, "language = \"zh-CN\"\n").unwrap();
        fs::rename(&temp, dir.join("ui.toml")).unwrap();

        assert_eq!(
            rx.recv_timeout(Duration::from_secs(2)),
            Ok(Language::ZhCn),
            "watcher should observe initial directory creation and atomic rename"
        );

        // Second atomic rename back to English should be picked up immediately.
        fs::write(&temp, "language = \"en\"\n").unwrap();
        fs::rename(&temp, dir.join("ui.toml")).unwrap();

        assert_eq!(
            rx.recv_timeout(Duration::from_secs(2)),
            Ok(Language::En),
            "watcher should observe subsequent atomic renames"
        );
    }
}
