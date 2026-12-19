//! Session-bus single-instance coordinator for `shisa-settings`.
//!
//! Ensures only one settings process holds polkit's retained authorization at
//! a time. A second launch forwards its target window to the running instance
//! over the session bus and exits immediately, while a background prewarm
//! exits quietly when an instance is already running.

use shisa_core::dbus::{SETTINGS_BUS_NAME, SETTINGS_INTERFACE, SETTINGS_PATH};
use std::time::Duration;
use zbus::fdo::{RequestNameFlags, RequestNameReply};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Launch {
    Settings,
    Restore,
    Background,
}

impl Launch {
    pub fn from_args(args: impl IntoIterator<Item = std::ffi::OsString>) -> Self {
        let mut restore = false;
        let mut background = false;
        for arg in args {
            if arg == "--restore-windows" {
                restore = true;
            } else if arg == "--background" {
                background = true;
            }
        }
        if restore {
            Self::Restore
        } else if background {
            Self::Background
        } else {
            Self::Settings
        }
    }
}

pub struct Activation {
    pub restore: bool,
    pub reply: Option<futures_channel::oneshot::Sender<Result<(), String>>>,
}

pub enum SingleInstance {
    /// Another instance is running and has been asked to focus or open the
    /// requested window. This process should exit cleanly.
    ActivatedExisting,
    /// Another instance is already running and this background launch does not
    /// need to open a window.
    AlreadyRunning,
    Failed(String),
    /// This process owns the single-instance service (or no session bus is
    /// reachable). Keep `_guard` alive for the process lifetime and read
    /// activation requests from `activations`.
    Primary {
        requests: async_channel::Sender<Activation>,
        activations: async_channel::Receiver<Activation>,
        _guard: Option<zbus::Connection>,
    },
}

struct Activator {
    tx: async_channel::Sender<Activation>,
}

#[zbus::interface(name = "io.github.RiverOnVenus.Shisa.Settings")]
impl Activator {
    async fn activate(&self, restore: bool) {
        let _ = self
            .tx
            .send(Activation {
                restore,
                reply: None,
            })
            .await;
    }
}

pub fn acquire(launch: Launch) -> SingleInstance {
    smol::block_on(acquire_async(launch, zbus::connection::Builder::session()))
}

async fn claim(conn: &zbus::Connection) -> bool {
    matches!(
        conn.request_name_with_flags(SETTINGS_BUS_NAME, RequestNameFlags::DoNotQueue.into())
            .await,
        Ok(RequestNameReply::PrimaryOwner | RequestNameReply::AlreadyOwner)
    )
}

async fn acquire_async(
    launch: Launch,
    builder: zbus::Result<zbus::connection::Builder<'_>>,
) -> SingleInstance {
    let (tx, rx) = async_channel::bounded(16);
    let Ok(builder) = builder else {
        return SingleInstance::Primary {
            requests: tx,
            activations: rx,
            _guard: None,
        };
    };
    let Ok(conn) = builder
        .method_timeout(Duration::from_secs(3))
        .serve_at(SETTINGS_PATH, Activator { tx: tx.clone() })
        .expect("valid settings object path")
        .build()
        .await
    else {
        return SingleInstance::Primary {
            requests: tx,
            activations: rx,
            _guard: None,
        };
    };

    if claim(&conn).await {
        return SingleInstance::Primary {
            requests: tx,
            activations: rx,
            _guard: Some(conn),
        };
    }

    let restore = match launch {
        Launch::Background => return SingleInstance::AlreadyRunning,
        Launch::Restore => true,
        Launch::Settings => false,
    };

    // Another instance owns the name; forward the launch request to it.
    let Err(error) = conn
        .call_method(
            Some(SETTINGS_BUS_NAME),
            SETTINGS_PATH,
            Some(SETTINGS_INTERFACE),
            "Activate",
            &(restore,),
        )
        .await
    else {
        return SingleInstance::ActivatedExisting;
    };

    // The previous owner may have vanished mid-call. Try claiming once more.
    if claim(&conn).await {
        return SingleInstance::Primary {
            requests: tx,
            activations: rx,
            _guard: Some(conn),
        };
    }

    SingleInstance::Failed(error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};

    #[test]
    fn launch_mode_parses_restore_and_background_flags() {
        assert_eq!(Launch::from_args(Vec::<OsString>::new()), Launch::Settings);
        assert_eq!(
            Launch::from_args([OsString::from("--background")]),
            Launch::Background
        );
        assert_eq!(
            Launch::from_args([OsString::from("--restore-windows")]),
            Launch::Restore
        );
        assert_eq!(
            Launch::from_args([
                OsString::from("--background"),
                OsString::from("--restore-windows")
            ]),
            Launch::Restore
        );
    }

    #[test]
    fn subsequent_launches_forward_to_the_original_owner() {
        let mut bus = Command::new("dbus-daemon")
            .args(["--session", "--nofork", "--print-address=1"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut address = String::new();
        BufReader::new(bus.stdout.take().unwrap())
            .read_line(&mut address)
            .unwrap();
        let result = smol::block_on(async {
            let connect = || zbus::connection::Builder::address(address.trim());
            let SingleInstance::Primary {
                activations,
                _guard: Some(_owner),
                ..
            } = acquire_async(Launch::Background, connect()).await
            else {
                return false;
            };
            if !matches!(
                acquire_async(Launch::Background, connect()).await,
                SingleInstance::AlreadyRunning
            ) || activations.try_recv().is_ok()
            {
                return false;
            }
            for (launch, restore) in [
                (Launch::Restore, true),
                (Launch::Settings, false),
                (Launch::Restore, true),
            ] {
                if !matches!(
                    acquire_async(launch, connect()).await,
                    SingleInstance::ActivatedExisting
                ) || !activations
                    .try_recv()
                    .is_ok_and(|request| request.restore == restore)
                {
                    return false;
                }
            }
            true
        });
        let _ = bus.kill();
        let _ = bus.wait();
        assert!(result);
    }
}
