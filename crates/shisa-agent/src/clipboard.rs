//! Clear Plasma's clipboard when a global lock hands over the desktop.
//!
//! Klipper owns the clipboard history in the user's session. shisad runs as
//! root and sends `GlobalLocked`; this module answers that signal on the
//! session bus, where the user's clipboard service is reachable.

use std::time::Duration;
use tracing::warn;
use zbus::blocking::Proxy;

const KLIPPER_BUS_NAME: &str = "org.kde.klipper";
const KLIPPER_PATH: &str = "/klipper";
const KLIPPER_INTERFACE: &str = "org.kde.klipper.klipper";
/// A clipboard service that stopped answering must not hold the agent's
/// signal thread behind the lock result.
const KLIPPER_TIMEOUT: Duration = Duration::from_secs(2);

trait ClearClipboard {
    fn clear_contents(&self) -> zbus::Result<()>;
    fn clear_history(&self) -> zbus::Result<()>;
}

struct Klipper<'a> {
    proxy: Proxy<'a>,
}

impl ClearClipboard for Klipper<'_> {
    fn clear_contents(&self) -> zbus::Result<()> {
        self.proxy.call::<_, (), ()>("clearClipboardContents", &())
    }

    fn clear_history(&self) -> zbus::Result<()> {
        self.proxy.call::<_, (), ()>("clearClipboardHistory", &())
    }
}

/// Clear both the current selection and Klipper's history. Clearing the
/// history matters even when the current clipboard is empty: the copied
/// secret may already be an older entry. A failure in one call still tries
/// the other.
fn clear_with(cleaner: &impl ClearClipboard) {
    if let Err(error) = cleaner.clear_contents() {
        warn!("Klipper: clear clipboard contents: {error}");
    }
    if let Err(error) = cleaner.clear_history() {
        warn!("Klipper: clear clipboard history: {error}");
    }
}

/// Clear the session clipboard. Missing Klipper (including other desktop
/// environments) only logs because the option is Plasma-specific.
pub(super) fn clear_session_clipboard() {
    let result = (|| -> zbus::Result<()> {
        let connection = zbus::blocking::connection::Builder::session()?
            .method_timeout(KLIPPER_TIMEOUT)
            .build()?;
        let proxy = Proxy::new(
            &connection,
            KLIPPER_BUS_NAME,
            KLIPPER_PATH,
            KLIPPER_INTERFACE,
        )?;
        clear_with(&Klipper { proxy });
        Ok(())
    })();
    if let Err(error) = result {
        warn!("Klipper: session bus: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::io::{BufRead, BufReader};
    use std::process::{Child, Command, Stdio};
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    struct FakeClipboard {
        calls: RefCell<Vec<&'static str>>,
        fail_contents: bool,
    }

    impl ClearClipboard for FakeClipboard {
        fn clear_contents(&self) -> zbus::Result<()> {
            self.calls.borrow_mut().push("contents");
            if self.fail_contents {
                return Err(zbus::Error::Failure("contents failed".into()));
            }
            Ok(())
        }

        fn clear_history(&self) -> zbus::Result<()> {
            self.calls.borrow_mut().push("history");
            Ok(())
        }
    }

    #[test]
    fn clears_the_current_selection_and_history() {
        let clipboard = FakeClipboard::default();
        clear_with(&clipboard);
        assert_eq!(*clipboard.calls.borrow(), ["contents", "history"]);
    }

    #[test]
    fn a_failed_contents_clear_still_clears_history() {
        let clipboard = FakeClipboard {
            fail_contents: true,
            ..Default::default()
        };
        clear_with(&clipboard);
        assert_eq!(*clipboard.calls.borrow(), ["contents", "history"]);
    }

    struct PrivateBus(Child);

    impl Drop for PrivateBus {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    struct FakeKlipper {
        calls: Arc<Mutex<Vec<&'static str>>>,
    }

    #[zbus::interface(name = "org.kde.klipper.klipper")]
    impl FakeKlipper {
        #[zbus(name = "clearClipboardContents")]
        fn clear_clipboard_contents(&self) {
            self.calls.lock().unwrap().push("contents");
        }

        #[zbus(name = "clearClipboardHistory")]
        fn clear_clipboard_history(&self) {
            self.calls.lock().unwrap().push("history");
        }
    }

    #[test]
    fn calls_the_plasma_klipper_methods_on_a_private_bus() {
        let directory = tempfile::tempdir().unwrap();
        let mut bus = PrivateBus(
            Command::new("/usr/bin/dbus-daemon")
                .args(["--session", "--nofork", "--print-address=1"])
                .arg(format!(
                    "--address=unix:tmpdir={}",
                    directory.path().display()
                ))
                .stdout(Stdio::piped())
                .spawn()
                .expect("dbus-daemon"),
        );
        let mut output = BufReader::new(bus.0.stdout.take().unwrap());
        let mut address = String::new();
        output.read_line(&mut address).unwrap();
        let address = address.trim();

        let calls = Arc::new(Mutex::new(Vec::new()));
        let _service = zbus::blocking::connection::Builder::address(address)
            .unwrap()
            .name(KLIPPER_BUS_NAME)
            .unwrap()
            .serve_at(
                KLIPPER_PATH,
                FakeKlipper {
                    calls: calls.clone(),
                },
            )
            .unwrap()
            .build()
            .unwrap();
        let connection = zbus::blocking::connection::Builder::address(address)
            .unwrap()
            .method_timeout(KLIPPER_TIMEOUT)
            .build()
            .unwrap();
        let proxy = Proxy::new(
            &connection,
            KLIPPER_BUS_NAME,
            KLIPPER_PATH,
            KLIPPER_INTERFACE,
        )
        .unwrap();
        clear_with(&Klipper { proxy });
        assert_eq!(*calls.lock().unwrap(), ["contents", "history"]);
    }
}
