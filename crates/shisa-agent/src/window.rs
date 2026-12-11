//! The compositor boundary for the session agent.

use crate::{Action, ActionSender};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tracing::debug;
use zbus::blocking::Connection;

mod kwin;
mod service;

pub(super) type SharedBackend = Arc<Mutex<Option<Box<dyn Backend>>>>;

/// Applies the daemon's window permissions to an unprivileged desktop session.
/// Calls are serialized by the agent, including the reads of daemon state
/// that determine what a refresh, restore or verification may reveal.
pub(super) trait Backend: Send {
    /// Reconcile window visibility with protected and allowed desktop app IDs.
    fn refresh(&mut self, protected: &[String], allowed: &[String]);

    /// Reconcile and return a fresh check and its backend-specific generation.
    fn verify(
        &mut self,
        protected: &[String],
        allowed: &[String],
    ) -> (u64, Result<WindowReport, NoReport>);

    /// Apply newly read permissions and request activation of an allowed app.
    /// The return value says whether the backend confirmed applying the state.
    fn restore(&mut self, protected: &[String], allowed: &[String], app: &str) -> bool;

    /// Request activation using the current permissions, without granting any.
    fn activate(&mut self, app: &str);

    /// Reapply the current permissions after the session unlocks.
    fn reapply(&mut self);
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct WindowReport {
    pub matched: u32,
    pub hidden: u32,
    /// App id to the number of windows that stayed visible, sorted by id.
    pub missed: Vec<(String, u32)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NoReport {
    /// There is no supported window layer on this session.
    NoWindowLayer,
    /// The backend could not confirm the result of this verification.
    Unconfirmed,
}

/// Keep the returned session connection alive to serve window requests.
pub(super) fn start(
    backend: &SharedBackend,
    tracker: Arc<Mutex<Tracker>>,
    actions: ActionSender,
    trusted_actions: ActionSender,
) -> Option<Connection> {
    let events = Arc::new(WindowEvents::new(tracker, trusted_actions));
    let ready = Arc::new(kwin::Ready::default());
    let service = service::start(events, actions, ready.clone())?;
    *backend.lock().unwrap() =
        kwin::KWinBackend::connect(ready).map(|backend| Box::new(backend) as Box<dyn Backend>);
    Some(service)
}

/// The focus and relock state shared by compositor events and daemon refreshes.
#[derive(Default)]
pub(super) struct Tracker {
    /// App id to its unfocus delay in seconds. Apps with the feature off are
    /// absent, and 1 means hide as soon as the window loses focus.
    pub relock: HashMap<String, u64>,
    unfocused: HashMap<String, Instant>,
    focused: Option<String>,
}

impl Tracker {
    pub fn may_relock(&self, app: &str) -> bool {
        self.focused.as_deref() != Some(app)
            && !self.unfocused.contains_key(app)
            && self.relock.get(app).is_some_and(|delay| *delay > 0)
    }

    /// Apps that have been unfocused longer than their delay. The entry is
    /// removed so the timer fires once per focus cycle.
    pub fn take_due(&mut self, now: Instant) -> Vec<String> {
        let mut due = Vec::new();
        let relock = &self.relock;
        self.unfocused.retain(|app, since| {
            let Some(seconds) = relock.get(app).copied() else {
                return false;
            };
            if seconds == 0 {
                return false;
            }
            let delay = if seconds == 1 {
                Duration::ZERO
            } else {
                Duration::from_secs(seconds)
            };
            if now.saturating_duration_since(*since) >= delay {
                due.push(app.clone());
                false
            } else {
                true
            }
        });
        due
    }

    /// Drop clocks for apps whose windows are not allowed to show. A lock
    /// hides those windows, and a clock started before it must not fire after
    /// the user unlocks and shows the window again.
    pub fn retain_allowed(&mut self, allowed: &[String]) {
        self.unfocused
            .retain(|app, _| allowed.iter().any(|a| a == app));
    }
}

pub(super) struct RestoreRequest {
    pub(super) app: String,
    pending: Arc<Mutex<HashSet<String>>>,
}

impl Drop for RestoreRequest {
    fn drop(&mut self) {
        self.pending.lock().unwrap().remove(&self.app);
    }
}

#[derive(Clone, Default)]
struct Inventory {
    version: (u64, u64),
    counts: HashMap<String, u32>,
}

enum WindowEvent {
    Focused,
    Unfocused,
    LastWindowClosed,
}

/// Receives events from authenticated compositor transports. The action worker
/// still asks shisad to authorize all restore requests.
struct WindowEvents {
    tracker: Arc<Mutex<Tracker>>,
    trusted_actions: ActionSender,
    pending_restores: Arc<Mutex<HashSet<String>>>,
    inventory: Mutex<Inventory>,
}

impl WindowEvents {
    fn new(tracker: Arc<Mutex<Tracker>>, trusted_actions: ActionSender) -> Self {
        Self {
            tracker,
            trusted_actions,
            pending_restores: Arc::default(),
            inventory: Mutex::default(),
        }
    }

    fn queue_restore(&self, app: String, actions: &ActionSender) -> Result<(), &'static str> {
        if !self.pending_restores.lock().unwrap().insert(app.clone()) {
            return Ok(());
        }
        actions.send(Action::Unlock(RestoreRequest {
            app,
            pending: self.pending_restores.clone(),
        }))
    }

    fn apply(&self, app_id: &str, event: WindowEvent) -> bool {
        let mut tracker = self.tracker.lock().unwrap();
        match event {
            WindowEvent::Unfocused => {
                if tracker.focused.as_deref() == Some(app_id) {
                    tracker.focused = None;
                }
                if tracker.relock.contains_key(app_id) {
                    tracker
                        .unfocused
                        .entry(app_id.to_string())
                        .or_insert_with(Instant::now);
                }
            }
            WindowEvent::Focused => {
                tracker.unfocused.remove(app_id);
                tracker.focused = Some(app_id.to_string());
            }
            WindowEvent::LastWindowClosed => {
                return self
                    .trusted_actions
                    .send(Action::AppWindowClosed(app_id.to_string()))
                    .is_ok();
            }
        }
        true
    }

    fn hidden_apps(&self) -> HashMap<String, u32> {
        self.inventory.lock().unwrap().counts.clone()
    }

    fn publish_hidden(&self, version: (u64, u64), counts: HashMap<String, u32>) -> bool {
        let previous = {
            let mut current = self.inventory.lock().unwrap();
            if version <= current.version {
                return false;
            }
            std::mem::replace(
                &mut *current,
                Inventory {
                    version,
                    counts: counts.clone(),
                },
            )
        };
        if let Err(error) = self
            .trusted_actions
            .send(Action::HiddenWindows(version, counts))
        {
            let mut current = self.inventory.lock().unwrap();
            if current.version == version {
                *current = previous;
            }
            debug!("hidden windows: {error}");
            return false;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{self, Receiver};

    pub(super) fn events_with_actions(
        tracker: Arc<Mutex<Tracker>>,
    ) -> (WindowEvents, ActionSender, Receiver<Action>) {
        let (actions, requests) = mpsc::sync_channel(crate::ACTION_QUEUE_CAPACITY);
        let queued = Arc::new(Mutex::new(0));
        let bus = ActionSender::new(
            actions.clone(),
            queued.clone(),
            crate::ACTION_QUEUE_CAPACITY - crate::TRUSTED_ACTION_RESERVE,
        );
        let trusted = ActionSender::new(actions, queued, crate::ACTION_QUEUE_CAPACITY);
        (WindowEvents::new(tracker, trusted), bus, requests)
    }

    #[test]
    fn restores_for_one_app_coalesce_until_the_worker_finishes() {
        let (events, bus, requests) = events_with_actions(Arc::default());
        events
            .queue_restore("app".into(), &events.trusted_actions)
            .unwrap();
        events.queue_restore("app".into(), &bus).unwrap();

        let Action::Unlock(active) = requests.try_recv().unwrap() else {
            panic!("expected an unlock request");
        };
        assert_eq!(active.app, "app");
        events
            .queue_restore("app".into(), &events.trusted_actions)
            .unwrap();
        assert!(requests.try_recv().is_err());

        events.queue_restore("other.app".into(), &bus).unwrap();
        assert!(
            matches!(requests.try_recv(), Ok(Action::Unlock(other)) if other.app == "other.app")
        );
        drop(active);
        events.queue_restore("app".into(), &bus).unwrap();
        assert!(matches!(requests.try_recv(), Ok(Action::Unlock(retry)) if retry.app == "app"));
    }

    #[test]
    fn a_long_unfocused_window_is_due() {
        let mut tracker = Tracker::default();
        let now = Instant::now();
        tracker.relock.insert("app".into(), 10);
        tracker.unfocused.insert("app".into(), now);
        assert!(tracker.take_due(now + Duration::from_secs(9)).is_empty());
        assert_eq!(
            tracker.take_due(now + Duration::from_secs(10)),
            vec!["app".to_string()]
        );
        assert!(tracker.take_due(now + Duration::from_secs(20)).is_empty());

        tracker.relock.insert("now".into(), 1);
        tracker.unfocused.insert("now".into(), now);
        assert_eq!(tracker.take_due(now), vec!["now".to_string()]);
    }

    #[test]
    fn a_disabled_app_drops_its_pending_relock() {
        let mut tracker = Tracker::default();
        let now = Instant::now();
        tracker.relock.insert("off".into(), 5);
        tracker.unfocused.insert("off".into(), now);
        tracker.relock.remove("off");
        assert!(tracker.take_due(now + Duration::from_secs(9)).is_empty());
        assert!(tracker.unfocused.is_empty());
    }

    #[test]
    fn a_lock_drops_the_clock_of_the_hidden_window() {
        let mut tracker = Tracker::default();
        let now = Instant::now();
        tracker.relock.insert("shown".into(), 60);
        tracker.relock.insert("hidden".into(), 60);
        tracker.unfocused.insert("shown".into(), now);
        tracker.unfocused.insert("hidden".into(), now);
        tracker.retain_allowed(&["shown".to_string()]);
        assert!(tracker.unfocused.contains_key("shown"));
        assert!(!tracker.unfocused.contains_key("hidden"));
    }

    #[test]
    fn regaining_focus_cancels_the_pending_hide() {
        let tracker = Arc::new(Mutex::new(Tracker::default()));
        tracker.lock().unwrap().relock.insert("app".into(), 5);
        let (events, _, _) = events_with_actions(tracker.clone());
        assert!(events.apply("app", WindowEvent::Unfocused));
        assert!(tracker.lock().unwrap().unfocused.contains_key("app"));
        assert!(events.apply("app", WindowEvent::Focused));
        assert!(!tracker.lock().unwrap().unfocused.contains_key("app"));
        assert!(!tracker.lock().unwrap().may_relock("app"));
        assert!(
            tracker
                .lock()
                .unwrap()
                .take_due(Instant::now() + Duration::from_secs(60))
                .is_empty()
        );
    }

    #[test]
    fn only_an_unfocused_event_starts_the_clock() {
        let tracker = Arc::new(Mutex::new(Tracker::default()));
        tracker.lock().unwrap().relock.insert("app".into(), 5);
        let (events, _, _) = events_with_actions(tracker.clone());
        assert!(events.apply("app", WindowEvent::Unfocused));
        assert!(tracker.lock().unwrap().unfocused.contains_key("app"));
        assert!(events.apply("other", WindowEvent::Unfocused));
        assert!(!tracker.lock().unwrap().unfocused.contains_key("other"));
    }

    #[test]
    fn a_closed_window_event_asks_the_agent_to_drop_window_permission() {
        let (events, _, requests) = events_with_actions(Arc::default());
        assert!(events.apply("app", WindowEvent::LastWindowClosed));
        assert!(matches!(
            requests.try_recv(),
            Ok(Action::AppWindowClosed(app)) if app == "app"
        ));
    }

    #[test]
    fn an_unqueued_hidden_report_keeps_the_last_inventory_and_can_be_retried() {
        let (actions, requests) = mpsc::sync_channel(1);
        let queued = Arc::new(Mutex::new(0));
        let events = WindowEvents::new(
            Arc::default(),
            ActionSender::new(actions, queued.clone(), 1),
        );
        let counts = HashMap::from([("app".to_owned(), 1)]);
        assert!(events.publish_hidden((1, 1), counts.clone()));
        assert!(!events.publish_hidden((1, 2), HashMap::new()));
        assert_eq!(events.hidden_apps(), counts);

        assert!(matches!(
            requests.try_recv(),
            Ok(Action::HiddenWindows((1, 1), _))
        ));
        *queued.lock().unwrap() -= 1;
        assert!(events.publish_hidden((1, 2), HashMap::new()));
        assert!(!events.publish_hidden((1, 1), counts));
        assert!(events.hidden_apps().is_empty());
    }
}
