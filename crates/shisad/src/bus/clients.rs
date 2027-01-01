//! Registered settings windows per user and lock-invalidation tracking.

use std::collections::{HashMap, HashSet};
use zbus::Connection as AsyncConnection;

/// Settings windows per user, and the windows a lock has already invalidated.
///
/// polkit keeps `auth_admin_keep` against the caller's process, not the bus
/// connection, and its API does not let the root daemon revoke a session's
/// retained decision. A lock therefore tells the settings window to exit. The
/// locked names are also refused, so a window that misses the signal cannot
/// apply a change before the decision expires (docs/subsystems/authentication.md).
#[derive(Default)]
pub struct SettingsClients {
    clients: HashMap<u32, HashMap<String, bool>>,
}

/// Registration needs no authentication. The settings app is single-instance
/// per user, so a small bound covers stale names without letting a local
/// account grow the daemon without limit.
const MAX_SETTINGS_CLIENTS: usize = 8;

impl SettingsClients {
    pub(super) fn register(&mut self, uid: u32, sender: String) -> bool {
        let clients = self.clients.entry(uid).or_default();
        if clients.contains_key(&sender) {
            return true;
        }
        if clients.len() >= MAX_SETTINGS_CLIENTS {
            return false;
        }
        clients.insert(sender, false);
        true
    }

    pub(super) fn senders(&self, uid: u32) -> Vec<String> {
        self.clients
            .get(&uid)
            .map(|clients| clients.keys().cloned().collect())
            .unwrap_or_default()
    }

    pub(super) fn prune(&mut self, uid: u32, disconnected: &HashSet<String>) {
        if let Some(clients) = self.clients.get_mut(&uid) {
            clients.retain(|name, _| !disconnected.contains(name));
        }
    }

    /// Locked registrations keep their slots until the connection closes.
    pub(super) fn invalidate(&mut self, uid: u32) -> Vec<String> {
        self.clients
            .get_mut(&uid)
            .into_iter()
            .flatten()
            .map(|(name, locked)| {
                *locked = true;
                name.clone()
            })
            .collect()
    }

    pub(super) fn is_locked(&self, uid: u32, sender: &str) -> bool {
        self.clients
            .get(&uid)
            .and_then(|clients| clients.get(sender))
            .copied()
            .unwrap_or(false)
    }
}

pub(super) async fn name_has_owner(conn: &AsyncConnection, name: &str) -> Option<bool> {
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_registration_keeps_locked_clients_in_the_capacity_limit() {
        let mut clients = SettingsClients::default();
        for index in 0..MAX_SETTINGS_CLIENTS {
            assert!(clients.register(1, format!(":1.{index}")));
        }
        assert!(!clients.register(1, ":1.extra".into()));

        let locked = clients.invalidate(1);
        assert_eq!(locked.len(), MAX_SETTINGS_CLIENTS);
        for index in 0..MAX_SETTINGS_CLIENTS {
            assert!(clients.is_locked(1, &format!(":1.{index}")));
        }

        assert!(clients.register(1, ":1.0".into()));
        assert!(clients.is_locked(1, ":1.0"));
        assert!(!clients.register(1, ":2.new".into()));
        clients.prune(1, &HashSet::from([":1.0".into()]));
        assert!(clients.register(1, ":2.new".into()));
    }

    #[test]
    fn settings_pruning_preserves_new_registrations() {
        let mut clients = SettingsClients::default();
        assert!(clients.register(1, ":1.old".into()));
        assert_eq!(clients.senders(1), vec![":1.old"]);
        assert!(clients.register(1, ":1.current".into()));
        clients.prune(1, &HashSet::from([":1.old".into()]));
        assert_eq!(clients.senders(1), vec![":1.current"]);
    }
}
