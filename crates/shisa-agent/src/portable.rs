//! Stopping the Portable sandboxes that refused launches leave behind.

use std::collections::{HashMap, HashSet};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use tracing::{debug, warn};
use zbus::blocking::Proxy;

/// How long a resolved Portable sandbox id is reused for a refused launch.
/// The desktop files and Portable configs are re-read after this, so a
/// renamed entry or a repaired configuration is picked up without a restart.
const PORTABLE_LOOKUP_TTL: Duration = Duration::from_secs(60);

/// How long a Portable controller has to answer `Stop`. One worker serves
/// every refused launch, so a controller that keeps its connection open but
/// never answers would hold the queue: later sandboxes would stay alive and a
/// retry would connect to the empty one instead of executing the target.
const PORTABLE_STOP_TIMEOUT: Duration = Duration::from_secs(5);

/// App ids waiting for a Portable cleanup, with the sender that queues them.
type PortableQueue = (mpsc::Sender<String>, Arc<Mutex<HashSet<String>>>);

/// Stops the Portable sandboxes left behind by refused launches.
///
/// Portable keeps the controller and an empty sandbox alive after a denied
/// exec, so a later launch connects to that sandbox without executing the
/// target again. The controller is named by the Portable config's sandbox
/// id, which can differ from the desktop id.
///
/// A refused launch is often retried in a loop and the daemon sends one
/// signal per refusal. Each signal used to start its own thread and walk
/// every desktop file, so a burst multiplied both. One worker serializes the
/// work, the queued set collapses repeats of an app that is still waiting,
/// and a resolved id is reused for [`PORTABLE_LOOKUP_TTL`].
pub(crate) struct PortableStops {
    queue: Option<PortableQueue>,
}

impl PortableStops {
    pub(crate) fn start() -> Self {
        let (tx, rx) = mpsc::channel::<String>();
        let queued: Arc<Mutex<HashSet<String>>> = Arc::default();
        let taken = queued.clone();
        let spawned = thread::Builder::new()
            .name("portable".into())
            .spawn(move || {
                let mut cache = PortableCache::default();
                for app in rx {
                    taken.lock().unwrap().remove(&app);
                    cache.stop(&app);
                }
            });
        match spawned {
            Ok(_) => PortableStops {
                queue: Some((tx, queued)),
            },
            Err(e) => {
                // Without the worker the caller stops the sandbox itself on
                // the receiving thread, as it did before.
                warn!("portable cleanup: {e}");
                PortableStops { queue: None }
            }
        }
    }

    pub(crate) fn stop(&self, app: &str) {
        let Some((tx, queued)) = &self.queue else {
            stop_portable(app);
            return;
        };
        {
            let mut queued = queued.lock().unwrap();
            if !queued.insert(app.to_string()) {
                return;
            }
        }
        if tx.send(app.to_string()).is_err() {
            queued.lock().unwrap().remove(app);
        }
    }
}

/// Sandbox ids resolved recently, keyed by app id. A resolution walks the
/// desktop files and the Portable configs, so a burst of refusals for one
/// app must not repeat it.
#[derive(Default)]
struct PortableCache {
    ids: HashMap<String, (Instant, Option<String>)>,
}

impl PortableCache {
    fn stop(&mut self, app: &str) {
        let now = Instant::now();
        self.ids
            .retain(|_, (at, _)| now.saturating_duration_since(*at) < PORTABLE_LOOKUP_TTL);
        let sandbox = match self.ids.get(app) {
            Some((_, id)) => id.clone(),
            None => {
                // A renamed entry or a changed Portable config is picked up
                // after the TTL. A stale id only means one Stop call is
                // missed, which is the same result as a failed resolution.
                let id = shisa_core::desktop::portable_sandbox_id(
                    app,
                    &shisa_core::desktop::Env::current(),
                );
                self.ids.insert(app.to_string(), (now, id.clone()));
                id
            }
        };
        if let Some(sandbox) = sandbox {
            stop_portable_sandbox(&sandbox);
        }
    }
}

/// Stop the Portable sandbox of `app_id` on the calling thread. This is the
/// fallback for a process that could not start the cleanup worker. See
/// [`PortableStops`] for the normal path and why the sandbox has to go.
fn stop_portable(app_id: &str) {
    let Some(sandbox) =
        shisa_core::desktop::portable_sandbox_id(app_id, &shisa_core::desktop::Env::current())
    else {
        return;
    };
    stop_portable_sandbox(&sandbox);
}

fn stop_portable_sandbox(sandbox: &str) {
    // The timeout is set on the connection because the blocking proxy call
    // below takes it from there. Without one, a stalled controller would hold
    // the only worker for as long as it stays connected.
    let Ok(conn) = zbus::blocking::connection::Builder::session()
        .and_then(|builder| builder.method_timeout(PORTABLE_STOP_TIMEOUT).build())
    else {
        debug!("portable stop for {sandbox}: no session bus");
        return;
    };
    let name = format!("top.kimiblock.portable.{sandbox}");
    let Ok(proxy) = Proxy::new(
        &conn,
        name.as_str(),
        "/top/kimiblock/portable/daemon",
        "top.kimiblock.Portable.Controller",
    ) else {
        return;
    };
    if let Err(error) = proxy.call::<_, _, ()>("Stop", &()) {
        debug!("portable stop for {sandbox}: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// Only one test may change `DBUS_SESSION_BUS_ADDRESS`.
    static PORTABLE_TEST: Mutex<()> = Mutex::new(());

    struct FakePortable {
        stopped: Arc<AtomicBool>,
    }

    #[zbus::interface(name = "top.kimiblock.Portable.Controller")]
    impl FakePortable {
        fn stop(&self) {
            self.stopped.store(true, Ordering::SeqCst);
        }
    }

    struct TestBus {
        child: std::process::Child,
        dir: std::path::PathBuf,
    }

    impl Drop for TestBus {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// A private session bus, or None when `dbus-daemon` is unavailable.
    fn test_bus(name: &str) -> Option<TestBus> {
        let dir = std::env::temp_dir().join(format!(
            "shisa-agent-portable-{}-{name}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).ok()?;
        let socket = dir.join("bus.sock");
        let config = dir.join("bus.conf");
        let xml = format!(
            r#"<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>session</type>
  <listen>unix:path={}</listen>
  <auth>EXTERNAL</auth>
  <policy context="default">
    <allow user="*"/>
    <allow send_destination="*" eavesdrop="true"/>
    <allow eavesdrop="true"/>
    <allow own="*"/>
  </policy>
</busconfig>
"#,
            socket.display()
        );
        std::fs::write(&config, xml).ok()?;
        let child = std::process::Command::new("dbus-daemon")
            .args(["--config-file", config.to_str()?, "--nofork"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .ok()?;
        let deadline = Instant::now() + Duration::from_secs(5);
        while !socket.exists() {
            if Instant::now() >= deadline {
                let mut child = child;
                let _ = child.kill();
                let _ = child.wait();
                let _ = std::fs::remove_dir_all(&dir);
                return None;
            }
            thread::sleep(Duration::from_millis(20));
        }
        Some(TestBus { child, dir })
    }

    /// Restore the session address after the test, including on panic.
    struct SessionAddress(Option<std::ffi::OsString>);

    impl SessionAddress {
        fn set(address: &str) -> Self {
            let previous = std::env::var_os("DBUS_SESSION_BUS_ADDRESS");
            unsafe { std::env::set_var("DBUS_SESSION_BUS_ADDRESS", address) };
            Self(previous)
        }
    }

    impl Drop for SessionAddress {
        fn drop(&mut self) {
            match self.0.take() {
                Some(value) => unsafe { std::env::set_var("DBUS_SESSION_BUS_ADDRESS", value) },
                None => unsafe { std::env::remove_var("DBUS_SESSION_BUS_ADDRESS") },
            }
        }
    }

    #[test]
    fn a_refused_launch_stops_the_portable_controller_on_the_session_bus() {
        let _serial = PORTABLE_TEST.lock().unwrap_or_else(|e| e.into_inner());
        let Some(bus) = test_bus("stop") else {
            eprintln!("skip portable stop: no dbus-daemon");
            return;
        };
        let address = format!("unix:path={}", bus.dir.join("bus.sock").display());
        let _env = SessionAddress::set(&address);
        let stopped = Arc::new(AtomicBool::new(false));
        let service = zbus::blocking::connection::Builder::address(address.as_str())
            .unwrap()
            .name("top.kimiblock.portable.com.example.app")
            .unwrap()
            .serve_at(
                "/top/kimiblock/portable/daemon",
                FakePortable {
                    stopped: stopped.clone(),
                },
            )
            .unwrap()
            .build()
            .unwrap();

        stop_portable_sandbox("com.example.app");
        assert!(stopped.load(Ordering::SeqCst), "Stop was not called");

        // A missing controller is ignored, not a panic.
        stop_portable_sandbox("com.example.missing");
        drop(service);
    }
}
