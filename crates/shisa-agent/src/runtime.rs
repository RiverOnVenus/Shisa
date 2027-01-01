//! Long-running agent runtime: unified async system-bus watcher and
//! single-owner coordinator event loop.

use crate::actions::{Mailbox, RecvItem};
use crate::coordinator::{CoordinatorState, InternalEvent};
use crate::tray_state::TrayCell;
use crate::workers::Workers;
use futures_lite::StreamExt;
use shisa_core::dbus::{BUS_NAME, INTERFACE, ManagerProxy};
use shisa_core::i18n;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};
use tracing::{error, info, warn};
use zbus::message::Type;
use zbus::{Connection as AsyncConnection, MatchRule, MessageStream};

const SYSTEM_METHOD_TIMEOUT: Duration = Duration::from_secs(2);
const REGISTER_HEARTBEAT_SUBSCRIBED: Duration = Duration::from_secs(60);
const REGISTER_HEARTBEAT_FALLBACK: Duration = Duration::from_secs(3);

/// Run the single-owner coordinator event loop on the calling thread.
pub(crate) fn run_coordinator(
    mailbox: Arc<Mailbox<InternalEvent>>,
    tray: &impl TrayCell,
    workers: Workers,
) -> ! {
    let mut state = CoordinatorState::new(i18n::current());
    let mut effects = Vec::new();
    let restore_gate = mailbox.restore_gate().clone();

    loop {
        let deadline = state.next_deadline();
        let item = mailbox.recv_until(deadline);
        let now = Instant::now();
        let mut tray_dirty = false;

        match item {
            RecvItem::Internal(event) => {
                tray_dirty |= state.on_internal(event, &restore_gate, now, &mut effects);
            }
            RecvItem::Action(action) => {
                tray_dirty |= state.on_action(action, &restore_gate, now, &mut effects);
            }
            RecvItem::Timeout => {}
            RecvItem::Closed => std::process::exit(0),
        }

        // Drain any additional higher-priority items already queued before
        // pushing one coalesced tray projection.
        while let Some(next) = mailbox.try_recv() {
            let now = Instant::now();
            match next {
                RecvItem::Internal(event) => {
                    tray_dirty |= state.on_internal(event, &restore_gate, now, &mut effects);
                }
                RecvItem::Action(action) => {
                    tray_dirty |= state.on_action(action, &restore_gate, now, &mut effects);
                }
                RecvItem::Timeout => {}
                RecvItem::Closed => std::process::exit(0),
            }
        }

        tray_dirty |= state.on_tick(Instant::now(), &mut effects);

        if tray_dirty {
            let snapshot = state.tray_snapshot();
            let _ = tray.update(|view| view.apply_snapshot(&snapshot));
        }

        for effect in effects.drain(..) {
            workers.dispatch(effect);
        }
    }
}

/// Start the single async system-bus watcher that merges daemon supervision
/// (`NameOwnerChanged` + periodic `RegisterAgent`) and `shisad` signal
/// delivery onto one OS thread and one system-bus connection.
pub(crate) fn spawn_system_bus_watcher(mailbox: Arc<Mailbox<InternalEvent>>) -> zbus::Result<()> {
    let conn = futures_lite::future::block_on(
        zbus::connection::Builder::system()?
            .method_timeout(SYSTEM_METHOD_TIMEOUT)
            .build(),
    )?;
    thread::Builder::new()
        .name("system-bus".into())
        .spawn(move || {
            futures_lite::future::block_on(system_bus_loop(conn, mailbox));
        })
        .expect("system-bus thread");
    Ok(())
}

async fn async_name_has_owner(conn: &AsyncConnection, name: &str) -> bool {
    conn.call_method(
        Some("org.freedesktop.DBus"),
        "/org/freedesktop/DBus",
        Some("org.freedesktop.DBus"),
        "NameHasOwner",
        &(name,),
    )
    .await
    .ok()
    .and_then(|reply| reply.body().deserialize::<bool>().ok())
    .unwrap_or(false)
}

async fn check_and_register(
    conn: &AsyncConnection,
    mailbox: &Mailbox<InternalEvent>,
    online: &mut bool,
) {
    let present = async_name_has_owner(conn, BUS_NAME).await;
    if present {
        match ManagerProxy::new(conn).await {
            Ok(manager) => match manager.register_agent().await {
                Ok(()) => {
                    if !*online {
                        info!("registered with shisad");
                        *online = true;
                    }
                    mailbox.send_internal(InternalEvent::DaemonOnline);
                }
                Err(error) => warn!("register: {error}"),
            },
            Err(error) => warn!("register: {error}"),
        }
    } else if *online {
        info!("shisad is gone");
        *online = false;
        mailbox.send_internal(InternalEvent::DaemonOffline);
    }
}

enum BusWake {
    Signal(Option<zbus::Result<zbus::Message>>),
    Owner(Option<zbus::Result<zbus::Message>>),
    Heartbeat,
}

async fn system_bus_loop(conn: AsyncConnection, mailbox: Arc<Mailbox<InternalEvent>>) {
    let signal_rule = match MatchRule::builder()
        .msg_type(Type::Signal)
        .sender(BUS_NAME)
        .and_then(|rule| rule.interface(INTERFACE))
        .map(|rule| rule.build())
    {
        Ok(rule) => rule,
        Err(error) => {
            error!("match rule: {error}");
            std::process::exit(1);
        }
    };
    let mut signals = match MessageStream::for_match_rule(signal_rule, &conn, None).await {
        Ok(stream) => stream,
        Err(error) => {
            // Without the match rule the tray would claim online while missing
            // every StateChanged signal. Exit so systemd retries cleanly.
            error!("signals: {error}");
            std::process::exit(1);
        }
    };

    let owner_rule = MatchRule::builder()
        .msg_type(Type::Signal)
        .sender("org.freedesktop.DBus")
        .and_then(|rule| rule.interface("org.freedesktop.DBus"))
        .and_then(|rule| rule.member("NameOwnerChanged"))
        .and_then(|rule| rule.arg(0, BUS_NAME))
        .map(|rule| rule.build());

    let mut owners = match owner_rule {
        Ok(rule) => match MessageStream::for_match_rule(rule, &conn, None).await {
            Ok(stream) => Some(stream),
            Err(error) => {
                warn!("cannot watch shisad's bus name, polling instead: {error}");
                None
            }
        },
        Err(error) => {
            warn!("cannot watch shisad's bus name, polling instead: {error}");
            None
        }
    };

    let mut online = false;
    check_and_register(&conn, &mailbox, &mut online).await;

    let mut next_heartbeat = Instant::now()
        + if owners.is_some() {
            REGISTER_HEARTBEAT_SUBSCRIBED
        } else {
            REGISTER_HEARTBEAT_FALLBACK
        };

    loop {
        let wake = {
            let signal_fut = async { BusWake::Signal(signals.next().await) };
            let owner_fut = async {
                match owners.as_mut() {
                    Some(stream) => BusWake::Owner(stream.next().await),
                    None => std::future::pending().await,
                }
            };
            let timer_fut = async {
                async_io::Timer::at(next_heartbeat).await;
                BusWake::Heartbeat
            };
            futures_lite::future::or(signal_fut, futures_lite::future::or(owner_fut, timer_fut))
                .await
        };

        match wake {
            BusWake::Signal(Some(Ok(message))) => {
                dispatch_signal(&message, &mailbox);
            }
            BusWake::Signal(Some(Err(error))) => {
                if conn.is_closed() {
                    error!("system bus connection closed, restarting the agent");
                    std::process::exit(1);
                }
                warn!("signal stream: {error}");
                async_io::Timer::after(Duration::from_millis(100)).await;
            }
            BusWake::Signal(None) => {
                error!("signal stream ended, restarting the agent");
                std::process::exit(1);
            }
            BusWake::Owner(Some(Ok(_))) => {
                check_and_register(&conn, &mailbox, &mut online).await;
                next_heartbeat = Instant::now() + REGISTER_HEARTBEAT_SUBSCRIBED;
            }
            BusWake::Owner(Some(Err(_)) | None) => {
                owners = None;
                check_and_register(&conn, &mailbox, &mut online).await;
                next_heartbeat = Instant::now() + REGISTER_HEARTBEAT_FALLBACK;
            }
            BusWake::Heartbeat => {
                if conn.is_closed() {
                    error!("system bus connection closed, restarting the agent");
                    std::process::exit(1);
                }
                check_and_register(&conn, &mailbox, &mut online).await;
                next_heartbeat = Instant::now()
                    + if owners.is_some() {
                        REGISTER_HEARTBEAT_SUBSCRIBED
                    } else {
                        REGISTER_HEARTBEAT_FALLBACK
                    };
            }
        }
    }
}

fn dispatch_signal(message: &zbus::Message, mailbox: &Mailbox<InternalEvent>) {
    let Some(member) = message.header().member().map(|m| m.as_str().to_string()) else {
        return;
    };
    match member.as_str() {
        "FoldersChanged" => {
            mailbox.send_internal(InternalEvent::FoldersChanged);
        }
        "GlobalLocked" => {
            mailbox.send_internal(InternalEvent::GlobalLocked);
        }
        "StateChanged" => {
            if let Ok((app, unlocked)) = message.body().deserialize::<(String, bool)>() {
                mailbox.send_internal(InternalEvent::StateChanged { app, unlocked });
            }
        }
        "LaunchRefused" => {
            if let Ok((app,)) = message.body().deserialize::<(String,)>() {
                mailbox.send_internal(InternalEvent::LaunchRefused { app });
            }
        }
        "SessionUnlocked" => {
            info!("screen unlocked, reapplying window permissions");
            mailbox.send_internal(InternalEvent::SessionUnlocked);
        }
        _ => {}
    }
}
