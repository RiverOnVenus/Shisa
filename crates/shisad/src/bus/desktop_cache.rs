//! Per-user desktop-scan caches for `ListInstalled` and `ResolveApp`.

use shisa_core::dbus::{InstalledAppRow, ResolvedApp};
use shisa_core::error::{ErrorCode, ShisaError, ShisaResult};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How long desktop-file scan results are reused without a metadata change.
/// Directory timestamps invalidate them sooner after an install or removal;
/// this bounds in-place edits and changes to the session environment.
const DESKTOP_CACHE_AGE: Duration = Duration::from_secs(30);
/// How often a valid cache rechecks its directory metadata. Installs and
/// removals are seen within this window; the alternative would stat the
/// directories on every UI request.
const STAMP_REVALIDATE: Duration = Duration::from_millis(250);
const CACHE_USERS: usize = 64;
const CACHE_APPS: usize = 256;

pub(super) struct InstalledSnapshot {
    stamp: shisa_core::desktop::DesktopStamp,
    built: Instant,
    checked: Instant,
    refreshing: bool,
    rows: Arc<Vec<InstalledAppRow>>,
}

pub(super) type InstalledCache = Arc<Mutex<HashMap<u32, InstalledSnapshot>>>;

pub(super) struct ResolvedSnapshot {
    stamp: shisa_core::desktop::DesktopStamp,
    built: Instant,
    checked: Instant,
    refreshing: bool,
    env: Arc<shisa_core::desktop::Env>,
    index: Arc<shisa_core::desktop::Index>,
    apps: HashMap<String, ResolvedApp>,
}

pub(super) type ResolvedCache = Arc<Mutex<HashMap<u32, ResolvedSnapshot>>>;

pub(super) struct Lookup<T> {
    pub(super) value: T,
    pub(super) refresh: bool,
}

fn stamp_current(stamp: &shisa_core::desktop::DesktopStamp, checked: &mut Instant) -> bool {
    if checked.elapsed() >= STAMP_REVALIDATE {
        if !stamp.matches() {
            return false;
        }
        *checked = Instant::now();
    }
    true
}

fn fresh(built: Instant) -> bool {
    built.elapsed() < DESKTOP_CACHE_AGE
}

pub(super) fn lookup_installed(
    cache: &InstalledCache,
    uid: u32,
) -> Option<Lookup<Arc<Vec<InstalledAppRow>>>> {
    let mut cache = cache.lock().unwrap();
    let entry = cache.get_mut(&uid)?;
    if !stamp_current(&entry.stamp, &mut entry.checked) {
        return None;
    }
    let refresh = !fresh(entry.built) && !entry.refreshing;
    if refresh {
        entry.refreshing = true;
    }
    Some(Lookup {
        value: entry.rows.clone(),
        refresh,
    })
}

pub(super) fn clear_installed_refresh(cache: &InstalledCache, uid: u32) {
    if let Some(entry) = cache.lock().unwrap().get_mut(&uid) {
        entry.refreshing = false;
    }
}

fn store_installed(
    cache: &InstalledCache,
    uid: u32,
    stamp: shisa_core::desktop::DesktopStamp,
    rows: Arc<Vec<InstalledAppRow>>,
    now: Instant,
) {
    let mut cache = cache.lock().unwrap();
    if cache.len() >= CACHE_USERS && !cache.contains_key(&uid) {
        cache.retain(|_, entry| entry.built.elapsed() < DESKTOP_CACHE_AGE);
        if cache.len() >= CACHE_USERS {
            cache.clear();
        }
    }
    cache.insert(
        uid,
        InstalledSnapshot {
            stamp,
            built: now,
            checked: now,
            refreshing: false,
            rows,
        },
    );
}

fn store_resolved(
    cache: &ResolvedCache,
    uid: u32,
    stamp: shisa_core::desktop::DesktopStamp,
    env: Arc<shisa_core::desktop::Env>,
    index: Arc<shisa_core::desktop::Index>,
    apps: HashMap<String, ResolvedApp>,
    now: Instant,
) {
    let mut cache = cache.lock().unwrap();
    if cache.len() >= CACHE_USERS && !cache.contains_key(&uid) {
        cache.retain(|_, entry| entry.built.elapsed() < DESKTOP_CACHE_AGE);
        if cache.len() >= CACHE_USERS {
            cache.clear();
        }
    }
    cache.insert(
        uid,
        ResolvedSnapshot {
            stamp,
            built: now,
            checked: now,
            refreshing: false,
            env,
            index,
            apps,
        },
    );
}

struct DesktopSnapshot {
    stamp: shisa_core::desktop::DesktopStamp,
    rows: Arc<Vec<InstalledAppRow>>,
    env: Arc<shisa_core::desktop::Env>,
    index: Arc<shisa_core::desktop::Index>,
}

fn scan_desktop_snapshot(uid: u32) -> Option<DesktopSnapshot> {
    let env = shisa_core::desktop::Env::for_user(uid)?;
    // Capture before scanning: a change during the scan leaves an old stamp,
    // so the next request rebuilds instead of keeping stale rows.
    let stamp = shisa_core::desktop::DesktopStamp::capture(&env);
    let (index, apps) = shisa_core::desktop::Index::scan_with_installed(&env);
    let rows = Arc::new(
        apps.into_iter()
            .map(|app| InstalledAppRow {
                id: app.id,
                name: app.name,
                icon: app.icon,
            })
            .collect(),
    );
    Some(DesktopSnapshot {
        stamp,
        rows,
        env: Arc::new(env),
        index: Arc::new(index),
    })
}

pub(super) fn rebuild_installed(
    installed: &InstalledCache,
    resolved: &ResolvedCache,
    uid: u32,
) -> ShisaResult<Arc<Vec<InstalledAppRow>>> {
    let Some(snapshot) = scan_desktop_snapshot(uid) else {
        installed.lock().unwrap().remove(&uid);
        resolved.lock().unwrap().remove(&uid);
        return Err(ShisaError::from_code(ErrorCode::NoHomeDirectory));
    };
    let now = Instant::now();
    store_installed(
        installed,
        uid,
        snapshot.stamp.clone(),
        snapshot.rows.clone(),
        now,
    );
    store_resolved(
        resolved,
        uid,
        snapshot.stamp,
        snapshot.env,
        snapshot.index,
        HashMap::new(),
        now,
    );
    Ok(snapshot.rows)
}

pub(super) fn fill_installed(
    installed: &InstalledCache,
    resolved: &ResolvedCache,
    uid: u32,
) -> ShisaResult<Arc<Vec<InstalledAppRow>>> {
    if let Some(hit) = lookup_installed(installed, uid)
        && !hit.refresh
    {
        return Ok(hit.value);
    }
    rebuild_installed(installed, resolved, uid)
}

pub(super) fn lookup_resolved(
    cache: &ResolvedCache,
    uid: u32,
    app_id: &str,
) -> Option<Lookup<ResolvedApp>> {
    let mut cache = cache.lock().unwrap();
    let entry = cache.get_mut(&uid)?;
    if !stamp_current(&entry.stamp, &mut entry.checked) {
        return None;
    }
    let value = entry.apps.get(app_id)?.clone();
    let refresh = !fresh(entry.built) && !entry.refreshing;
    if refresh {
        entry.refreshing = true;
    }
    Some(Lookup { value, refresh })
}

pub(super) fn clear_resolved_refresh(cache: &ResolvedCache, uid: u32) {
    if let Some(entry) = cache.lock().unwrap().get_mut(&uid) {
        entry.refreshing = false;
    }
}

pub(super) fn resolve_row(
    installed: &InstalledCache,
    cache: &ResolvedCache,
    uid: u32,
    app_id: &str,
) -> (ShisaResult<ResolvedApp>, Option<String>) {
    let cached = {
        let mut cache = cache.lock().unwrap();
        cache.get_mut(&uid).and_then(|entry| {
            if !stamp_current(&entry.stamp, &mut entry.checked) {
                return None;
            }
            let row = entry.apps.get(app_id)?.clone();
            let refresh = !fresh(entry.built) && !entry.refreshing;
            if refresh {
                entry.refreshing = true;
            }
            Some((row, refresh))
        })
    };
    if let Some((row, refresh)) = cached {
        return (Ok(row), refresh.then(|| app_id.to_string()));
    }
    let base = {
        let mut cache = cache.lock().unwrap();
        cache.get_mut(&uid).and_then(|entry| {
            if !stamp_current(&entry.stamp, &mut entry.checked) {
                return None;
            }
            let stale = !fresh(entry.built);
            let refresh = stale && !entry.refreshing;
            if refresh {
                entry.refreshing = true;
            }
            Some((entry.env.clone(), entry.index.clone(), refresh))
        })
    };
    if let Some((env, index, refresh)) = base {
        let row = match resolved_row(&index, &env, app_id) {
            Ok(row) => row,
            Err(error) => return (Err(error), refresh.then(|| app_id.to_string())),
        };
        {
            let mut cache = cache.lock().unwrap();
            if let Some(entry) = cache.get_mut(&uid)
                && Arc::ptr_eq(&entry.index, &index)
            {
                if entry.apps.len() >= CACHE_APPS && !entry.apps.contains_key(app_id) {
                    entry.apps.clear();
                }
                entry.apps.insert(app_id.to_string(), row.clone());
            }
        }
        return (Ok(row), refresh.then(|| app_id.to_string()));
    }
    let Some(snapshot) = scan_desktop_snapshot(uid) else {
        installed.lock().unwrap().remove(&uid);
        cache.lock().unwrap().remove(&uid);
        return (Err(ShisaError::from_code(ErrorCode::NoHomeDirectory)), None);
    };
    let resolved = resolved_row(&snapshot.index, &snapshot.env, app_id);
    let now = Instant::now();
    store_installed(installed, uid, snapshot.stamp.clone(), snapshot.rows, now);
    let mut apps = HashMap::new();
    if let Ok(row) = &resolved {
        apps.insert(app_id.to_string(), row.clone());
    }
    store_resolved(
        cache,
        uid,
        snapshot.stamp,
        snapshot.env,
        snapshot.index,
        apps,
        now,
    );
    (resolved, None)
}

fn resolved_row(
    index: &shisa_core::desktop::Index,
    env: &shisa_core::desktop::Env,
    app_id: &str,
) -> ShisaResult<ResolvedApp> {
    let found = shisa_core::desktop::resolve_in(index, app_id, env)
        .map_err(|error| ShisaError::new(ErrorCode::DesktopNotFound, error.to_string()))?;
    let language = env.language();
    Ok(ResolvedApp {
        paths: found
            .paths
            .iter()
            .map(|path| path.display().to_string())
            .collect(),
        caveats: found
            .notes
            .iter()
            .map(|note| note.message(language))
            .collect(),
    })
}

pub(super) fn rebuild_resolved(
    installed: &InstalledCache,
    cache: &ResolvedCache,
    uid: u32,
    app_id: &str,
) -> ShisaResult<()> {
    let Some(snapshot) = scan_desktop_snapshot(uid) else {
        installed.lock().unwrap().remove(&uid);
        cache.lock().unwrap().remove(&uid);
        return Err(ShisaError::from_code(ErrorCode::NoHomeDirectory));
    };
    let resolved = resolved_row(&snapshot.index, &snapshot.env, app_id);
    let now = Instant::now();
    store_installed(installed, uid, snapshot.stamp.clone(), snapshot.rows, now);
    let mut apps = HashMap::new();
    if let Ok(row) = &resolved {
        apps.insert(app_id.to_string(), row.clone());
    }
    // Store the fresh index even when the app itself is gone, so a later read
    // does not keep serving the stale row and retrying the same refresh.
    store_resolved(
        cache,
        uid,
        snapshot.stamp,
        snapshot.env,
        snapshot.index,
        apps,
        now,
    );
    resolved.map(|_| ())
}
