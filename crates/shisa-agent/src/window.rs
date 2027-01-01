//! The compositor boundary for the session agent.

use crate::actions::{Action, ActionSender};
use shisa_core::dbus::{NotificationFileStatus, RecentFilesFileStatus};
use shisa_core::error::ShisaResult;
use shisa_core::privacy::{HealthCheckItem, ModuleFileStatus, ModuleStatusReport};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tracing::debug;
use zbus::blocking::Connection;

mod kwin;
mod service;

/// Applies the daemon's window permissions to an unprivileged desktop session.
/// Owned exclusively by the window worker, eliminating cross-thread backend
/// lock contention.
pub(crate) trait Backend: Send {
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
pub(crate) struct WindowReport {
    pub matched: u32,
    pub hidden: u32,
    /// App id to the number of windows that stayed visible, sorted by id.
    pub missed: Vec<(String, u32)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NoReport {
    /// There is no supported window layer on this session.
    NoWindowLayer,
    /// The backend could not confirm the result of this verification.
    Unconfirmed,
}

/// Asynchronous dispatcher for session-bus privacy status, health-check, and
/// file-undo requests so they run on the dedicated `privacy` worker instead of
/// spawning ad-hoc threads on the D-Bus executor.
pub(crate) trait SessionPrivacyOps: Send + Sync + 'static {
    fn privacy_modules_status(
        &self,
    ) -> futures_channel::oneshot::Receiver<ShisaResult<Vec<ModuleStatusReport>>>;
    fn file_changes_status(
        &self,
    ) -> futures_channel::oneshot::Receiver<ShisaResult<Vec<ModuleFileStatus>>>;
    fn undo_file_changes(
        &self,
        module_id: String,
    ) -> futures_channel::oneshot::Receiver<ShisaResult<()>>;
    fn privacy_health_checks(
        &self,
    ) -> futures_channel::oneshot::Receiver<ShisaResult<Vec<HealthCheckItem>>>;
    fn notifications_status(
        &self,
    ) -> futures_channel::oneshot::Receiver<ShisaResult<NotificationFileStatus>>;
    fn reset_notifications(&self) -> futures_channel::oneshot::Receiver<ShisaResult<()>>;
    fn recent_files_status(
        &self,
    ) -> futures_channel::oneshot::Receiver<ShisaResult<RecentFilesFileStatus>>;
    fn sync_recent_files(&self) -> futures_channel::oneshot::Receiver<ShisaResult<()>>;
}

/// Start the session-bus window service and construct the owned compositor
/// backend (if the runtime directory and session bus are available).
pub(crate) fn start(
    actions: ActionSender,
    trusted_actions: ActionSender,
    privacy_ops: Arc<dyn SessionPrivacyOps>,
) -> Option<(Connection, Option<Box<dyn Backend>>)> {
    let events = Arc::new(WindowEvents::new(trusted_actions));
    let ready = Arc::new(kwin::Ready::default());
    let service = service::start(events, actions, ready.clone(), privacy_ops)?;
    let backend =
        kwin::KWinBackend::connect(ready).map(|backend| Box::new(backend) as Box<dyn Backend>);
    Some((service, backend))
}

/// The focus and relock state owned exclusively by the coordinator.
#[derive(Default)]
pub(crate) struct Tracker {
    /// App id to its unfocus delay in seconds. Apps with the feature off are
    /// absent, and 1 means hide as soon as the window loses focus.
    pub relock: HashMap<String, u64>,
    unfocused: HashMap<String, Instant>,
    focused: Option<String>,
}

impl Tracker {
    pub fn on_focused(&mut self, app_id: &str) {
        self.unfocused.remove(app_id);
        self.focused = Some(app_id.to_string());
    }

    pub fn on_unfocused(&mut self, app_id: &str, now: Instant) {
        if self.focused.as_deref() == Some(app_id) {
            self.focused = None;
        }
        if self.relock.contains_key(app_id) {
            self.unfocused.entry(app_id.to_string()).or_insert(now);
        }
    }

    pub fn may_relock(&self, app: &str) -> bool {
        self.focused.as_deref() != Some(app)
            && !self.unfocused.contains_key(app)
            && self.relock.get(app).is_some_and(|delay| *delay > 0)
    }

    /// Earliest instant at which an unfocused window will become due for
    /// hiding, allowing the coordinator to sleep precisely instead of polling.
    pub fn next_deadline(&self) -> Option<Instant> {
        self.unfocused
            .iter()
            .filter_map(|(app, since)| {
                let seconds = self.relock.get(app).copied()?;
                if seconds == 0 {
                    return None;
                }
                let delay = if seconds == 1 {
                    Duration::ZERO
                } else {
                    Duration::from_secs(seconds)
                };
                Some(*since + delay)
            })
            .min()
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

/// Receives events from authenticated compositor transports and forwards them
/// into the coordinator's trusted lane.
struct WindowEvents {
    trusted_actions: ActionSender,
    inventory: Mutex<Inventory>,
    media_version: Mutex<(u64, u64)>,
}

impl WindowEvents {
    fn new(trusted_actions: ActionSender) -> Self {
        Self {
            trusted_actions,
            inventory: Mutex::default(),
            media_version: Mutex::default(),
        }
    }

    fn apply(&self, app_id: &str, event: WindowEvent) -> bool {
        let action = match event {
            WindowEvent::Unfocused => Action::WindowUnfocused(app_id.to_string()),
            WindowEvent::Focused => Action::WindowFocused(app_id.to_string()),
            WindowEvent::LastWindowClosed => Action::AppWindowClosed(app_id.to_string()),
        };
        self.trusted_actions.send(action).is_ok()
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

    fn publish_media_windows(&self, version: (u64, u64), windows: Vec<(u32, String)>) -> bool {
        let previous = {
            let mut current = self.media_version.lock().unwrap();
            if version <= *current {
                return false;
            }
            std::mem::replace(&mut *current, version)
        };
        if let Err(error) = self
            .trusted_actions
            .send(Action::MediaWindows(version, windows))
        {
            let mut current = self.media_version.lock().unwrap();
            if *current == version {
                *current = previous;
            }
            debug!("media windows: {error}");
            return false;
        }
        true
    }

    fn notify_dolphin(&self, pid: u32) {
        if let Err(error) = self.trusted_actions.send(Action::DolphinActivity(pid)) {
            debug!("dolphin activity: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::actions::{ActionLane, Mailbox, RecvItem};

    pub(super) fn events_with_actions() -> (WindowEvents, ActionSender, Arc<Mailbox<()>>) {
        let mailbox = Arc::new(Mailbox::<()>::default());
        let bus = ActionSender::untrusted(&mailbox);
        let trusted = ActionSender::trusted(&mailbox);
        (WindowEvents::new(trusted), bus, mailbox)
    }

    #[test]
    fn a_long_unfocused_window_is_due() {
        let mut tracker = Tracker::default();
        let now = Instant::now();
        tracker.relock.insert("app".into(), 10);
        tracker.unfocused.insert("app".into(), now);
        assert_eq!(tracker.next_deadline(), Some(now + Duration::from_secs(10)));
        assert!(tracker.take_due(now + Duration::from_secs(9)).is_empty());
        assert_eq!(
            tracker.take_due(now + Duration::from_secs(10)),
            vec!["app".to_string()]
        );
        assert!(tracker.take_due(now + Duration::from_secs(20)).is_empty());
        assert_eq!(tracker.next_deadline(), None);

        tracker.relock.insert("now".into(), 1);
        tracker.unfocused.insert("now".into(), now);
        assert_eq!(tracker.next_deadline(), Some(now));
        assert_eq!(tracker.take_due(now), vec!["now".to_string()]);
    }

    #[test]
    fn a_disabled_app_drops_its_pending_relock() {
        let mut tracker = Tracker::default();
        let now = Instant::now();
        tracker.relock.insert("off".into(), 5);
        tracker.unfocused.insert("off".into(), now);
        tracker.relock.remove("off");
        assert_eq!(tracker.next_deadline(), None);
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
        let mut tracker = Tracker::default();
        let now = Instant::now();
        tracker.relock.insert("app".into(), 5);
        tracker.on_unfocused("app", now);
        assert!(tracker.unfocused.contains_key("app"));
        tracker.on_focused("app");
        assert!(!tracker.unfocused.contains_key("app"));
        assert!(!tracker.may_relock("app"));
        assert!(tracker.take_due(now + Duration::from_secs(60)).is_empty());
    }

    #[test]
    fn only_an_unfocused_event_starts_the_clock() {
        let mut tracker = Tracker::default();
        let now = Instant::now();
        tracker.relock.insert("app".into(), 5);
        tracker.on_unfocused("app", now);
        assert!(tracker.unfocused.contains_key("app"));
        tracker.on_unfocused("other", now);
        assert!(!tracker.unfocused.contains_key("other"));
    }

    #[test]
    fn a_closed_window_event_asks_the_agent_to_drop_window_permission() {
        let (events, _, mailbox) = events_with_actions();
        assert!(events.apply("app", WindowEvent::LastWindowClosed));
        assert!(matches!(
            mailbox.try_recv(),
            Some(RecvItem::Action(Action::AppWindowClosed(app))) if app == "app"
        ));
    }

    #[test]
    fn an_unqueued_hidden_report_keeps_the_last_inventory_and_can_be_retried() {
        let mailbox = Arc::new(Mailbox::<()>::default());
        let events = WindowEvents::new(ActionSender::with_limit(&mailbox, ActionLane::Trusted, 1));
        let counts = HashMap::from([("app".to_owned(), 1)]);
        assert!(events.publish_hidden((1, 1), counts.clone()));
        assert!(!events.publish_hidden((1, 2), HashMap::new()));
        assert_eq!(events.hidden_apps(), counts);

        assert!(matches!(
            mailbox.try_recv(),
            Some(RecvItem::Action(Action::HiddenWindows((1, 1), _)))
        ));
        assert!(events.publish_hidden((1, 2), HashMap::new()));
        assert!(!events.publish_hidden((1, 1), counts));
        assert!(events.hidden_apps().is_empty());
    }
}
