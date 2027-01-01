//! Unified KDE desktop privacy module abstraction and static registry.
//!
//! Modules declare static metadata, reconcile idempotently against immutable
//! [`SessionSnapshot`] values produced by the coordinator, optionally react to
//! discrete [`PrivacyEvent`] notifications, expose structured status and
//! health checks, and (for modules that modify user-owned files) participate
//! in unified file-change reporting and undo.

pub(crate) mod modules;

use crate::actions::Mailbox;
use crate::coordinator::InternalEvent;
use shisa_core::privacy::{HealthCheckItem, ModuleFileStatus, ModuleStatusReport};
use std::io;
use std::sync::Arc;

/// Immutable session policy and state snapshot published by the coordinator
/// with a strictly monotonic `seq`. Future scene profiles (for example lend
/// mode or presentation mode) compose their effective settings into this
/// snapshot so downstream privacy modules converge automatically.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct SessionSnapshot {
    pub(crate) seq: u64,
    pub(crate) daemon_online: bool,
    pub(crate) protected_apps: Vec<String>,
    pub(crate) window_allowed: Vec<String>,
    pub(crate) notification_hiding: Vec<(String, bool)>,
    pub(crate) clear_clipboard_on_lock: bool,
    pub(crate) disable_recent_files: bool,
    pub(crate) has_folders: bool,
    pub(crate) hidden_window_count: u64,
}

/// Discrete one-shot or external stimulus events that cannot be expressed as
/// idempotent target-state reconciliation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PrivacyEvent {
    GlobalLocked,
    FoldersChanged,
    LaunchRefused {
        app: String,
    },
    WindowPidsReported {
        version: (u64, u64),
        windows: Vec<(u32, String)>,
    },
    DolphinActivity {
        pid: u32,
    },
}

/// Static descriptor advertised by every registered privacy module.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ModuleMeta {
    pub(crate) id: &'static str,
    pub(crate) name_en: &'static str,
    pub(crate) name_zh: &'static str,
    pub(crate) required_tools: &'static [&'static str],
    pub(crate) required_capabilities: &'static [&'static str],
    pub(crate) modifies_user_files: bool,
}

/// Shared runtime services handed to modules when the registry starts.
#[derive(Clone)]
pub(crate) struct ModuleContext {
    pub(crate) mailbox: Arc<Mailbox<InternalEvent>>,
    pub(crate) has_session_bus: bool,
}

/// Contract implemented by every desktop privacy module hosted in `shisa-agent`.
pub(crate) trait PrivacyModule: Send {
    fn meta(&self) -> ModuleMeta;

    fn start(&mut self, _ctx: &ModuleContext) {}

    fn reconcile(&mut self, _snapshot: &SessionSnapshot) {}

    fn on_event(&mut self, _event: &PrivacyEvent, _snapshot: &SessionSnapshot) {}

    fn status(&self, snapshot: &SessionSnapshot) -> ModuleStatusReport;

    fn file_changes(&self) -> io::Result<Option<ModuleFileStatus>> {
        Ok(None)
    }

    fn undo_file_changes(&mut self) -> io::Result<()> {
        Ok(())
    }

    fn health_checks(&self) -> Vec<HealthCheckItem> {
        Vec::new()
    }

    fn shutdown(&mut self) {}
}

/// Static registry owning all active privacy modules on the `privacy` worker.
#[derive(Default)]
pub(crate) struct PrivacyRegistry {
    modules: Vec<Box<dyn PrivacyModule>>,
    last_reconciled_seq: u64,
    last_snapshot: SessionSnapshot,
}

impl PrivacyRegistry {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn register(&mut self, module: Box<dyn PrivacyModule>) {
        let id = module.meta().id;
        assert!(
            !self.modules.iter().any(|existing| existing.meta().id == id),
            "duplicate privacy module id: {id}"
        );
        self.modules.push(module);
    }

    pub(crate) fn start_all(&mut self, ctx: &ModuleContext) {
        for module in &mut self.modules {
            module.start(ctx);
        }
    }

    pub(crate) fn reconcile_all(&mut self, snapshot: SessionSnapshot) {
        if snapshot.seq < self.last_reconciled_seq {
            return;
        }
        self.last_reconciled_seq = snapshot.seq;
        for module in &mut self.modules {
            module.reconcile(&snapshot);
        }
        self.last_snapshot = snapshot;
    }

    pub(crate) fn dispatch_event(&mut self, event: &PrivacyEvent) {
        for module in &mut self.modules {
            module.on_event(event, &self.last_snapshot);
        }
    }

    pub(crate) fn statuses(&self) -> Vec<ModuleStatusReport> {
        self.modules
            .iter()
            .map(|module| module.status(&self.last_snapshot))
            .collect()
    }

    pub(crate) fn file_changes(
        &self,
        module_id: Option<&str>,
    ) -> io::Result<Vec<ModuleFileStatus>> {
        let mut results = Vec::new();
        let mut matched = false;
        for module in &self.modules {
            let meta = module.meta();
            if let Some(target) = module_id
                && meta.id != target
            {
                continue;
            }
            matched = true;
            if !meta.modifies_user_files {
                continue;
            }
            if let Some(status) = module.file_changes()? {
                results.push(status);
            }
        }
        if let Some(target) = module_id
            && !matched
        {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("unknown privacy module: {target}"),
            ));
        }
        Ok(results)
    }

    pub(crate) fn undo_file_changes(&mut self, module_id: Option<&str>) -> io::Result<()> {
        let mut matched = false;
        for module in &mut self.modules {
            let meta = module.meta();
            if let Some(target) = module_id
                && meta.id != target
            {
                continue;
            }
            matched = true;
            if !meta.modifies_user_files {
                continue;
            }
            module.undo_file_changes()?;
        }
        if let Some(target) = module_id
            && !matched
        {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("unknown privacy module: {target}"),
            ));
        }
        Ok(())
    }

    pub(crate) fn health_checks(&self) -> Vec<HealthCheckItem> {
        let mut checks = Vec::new();
        for module in &self.modules {
            checks.extend(module.health_checks());
        }
        checks
    }

    pub(crate) fn shutdown_all(&mut self) {
        for module in &mut self.modules {
            module.shutdown();
        }
    }
}

/// Build the default desktop privacy module suite in deterministic order.
pub(crate) fn default_registry(window_layer_available: bool) -> PrivacyRegistry {
    let mut registry = PrivacyRegistry::new();
    registry.register(Box::new(modules::ClipboardModule::new()));
    registry.register(Box::new(modules::PortableModule::new()));
    registry.register(Box::new(modules::RecentFilesModule::new()));
    registry.register(Box::new(modules::NotificationsModule::new()));
    registry.register(Box::new(modules::MediaModule::new()));
    registry.register(Box::new(modules::FoldersModule::new()));
    registry.register(Box::new(modules::WindowLayerModule::new(
        window_layer_available,
    )));
    registry
}

#[cfg(test)]
mod tests {
    use super::*;
    use shisa_core::privacy::{HEALTH_NOTE, HEALTH_OK};
    use std::sync::Mutex;

    struct FakeModule {
        meta: ModuleMeta,
        reconciled: Arc<Mutex<Vec<u64>>>,
        events: Arc<Mutex<Vec<PrivacyEvent>>>,
        undone: Arc<Mutex<usize>>,
        pending: bool,
        health: Vec<HealthCheckItem>,
    }

    impl PrivacyModule for FakeModule {
        fn meta(&self) -> ModuleMeta {
            self.meta
        }

        fn reconcile(&mut self, snapshot: &SessionSnapshot) {
            self.reconciled.lock().unwrap().push(snapshot.seq);
        }

        fn on_event(&mut self, event: &PrivacyEvent, _snapshot: &SessionSnapshot) {
            self.events.lock().unwrap().push(event.clone());
        }

        fn status(&self, _snapshot: &SessionSnapshot) -> ModuleStatusReport {
            ModuleStatusReport {
                id: self.meta.id.into(),
                name_en: self.meta.name_en.into(),
                name_zh: self.meta.name_zh.into(),
                active: true,
                modifies_user_files: self.meta.modifies_user_files,
                detail_en: String::new(),
                detail_zh: String::new(),
                file_status: self.file_changes().ok().flatten().unwrap_or_default(),
            }
        }

        fn file_changes(&self) -> io::Result<Option<ModuleFileStatus>> {
            if !self.meta.modifies_user_files {
                return Ok(None);
            }
            Ok(Some(ModuleFileStatus {
                module_id: self.meta.id.into(),
                name_en: self.meta.name_en.into(),
                name_zh: self.meta.name_zh.into(),
                pending: self.pending,
                targets: vec!["/home/user/.config/example.rc".into()],
                item_count: u32::from(self.pending),
                item_unit: "settings".into(),
                snapshot_available: self.pending,
                error: String::new(),
            }))
        }

        fn undo_file_changes(&mut self) -> io::Result<()> {
            *self.undone.lock().unwrap() += 1;
            self.pending = false;
            Ok(())
        }

        fn health_checks(&self) -> Vec<HealthCheckItem> {
            self.health.clone()
        }
    }

    #[test]
    fn registry_skips_stale_snapshots_dispatches_events_and_undoes_file_modules() {
        let mut registry = PrivacyRegistry::new();
        let rec_a = Arc::new(Mutex::new(Vec::new()));
        let ev_a = Arc::new(Mutex::new(Vec::new()));
        let undo_a = Arc::new(Mutex::new(0));
        let undo_b = Arc::new(Mutex::new(0));

        registry.register(Box::new(FakeModule {
            meta: ModuleMeta {
                id: "mod-a",
                name_en: "Module A",
                name_zh: "模块 A",
                required_tools: &["tool-a"],
                required_capabilities: &[],
                modifies_user_files: true,
            },
            reconciled: rec_a.clone(),
            events: ev_a.clone(),
            undone: undo_a.clone(),
            pending: true,
            health: vec![HealthCheckItem {
                module_id: "mod-a".into(),
                check_id: "tool-a".into(),
                severity: HEALTH_OK,
                ..Default::default()
            }],
        }));
        registry.register(Box::new(FakeModule {
            meta: ModuleMeta {
                id: "mod-b",
                name_en: "Module B",
                name_zh: "模块 B",
                required_tools: &[],
                required_capabilities: &[],
                modifies_user_files: false,
            },
            reconciled: Arc::default(),
            events: Arc::default(),
            undone: undo_b.clone(),
            pending: false,
            health: vec![HealthCheckItem {
                module_id: "mod-b".into(),
                check_id: "cap".into(),
                severity: HEALTH_NOTE,
                ..Default::default()
            }],
        }));

        registry.reconcile_all(SessionSnapshot {
            seq: 2,
            ..Default::default()
        });
        // Stale seq=1 must be ignored.
        registry.reconcile_all(SessionSnapshot {
            seq: 1,
            ..Default::default()
        });
        registry.reconcile_all(SessionSnapshot {
            seq: 3,
            ..Default::default()
        });
        assert_eq!(*rec_a.lock().unwrap(), vec![2, 3]);

        registry.dispatch_event(&PrivacyEvent::GlobalLocked);
        assert_eq!(*ev_a.lock().unwrap(), vec![PrivacyEvent::GlobalLocked]);

        let files = registry.file_changes(None).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].module_id, "mod-a");
        assert!(files[0].pending);

        registry.undo_file_changes(None).unwrap();
        assert_eq!(*undo_a.lock().unwrap(), 1);
        assert_eq!(*undo_b.lock().unwrap(), 0);
        assert!(!registry.file_changes(Some("mod-a")).unwrap()[0].pending);
        assert!(registry.undo_file_changes(Some("missing")).is_err());

        let health = registry.health_checks();
        assert_eq!(health.len(), 2);
        assert_eq!(health[0].module_id, "mod-a");
        assert_eq!(health[1].module_id, "mod-b");
    }

    #[test]
    #[should_panic(expected = "duplicate privacy module id")]
    fn registry_rejects_duplicate_module_ids() {
        let mut registry = PrivacyRegistry::new();
        let make = || {
            Box::new(FakeModule {
                meta: ModuleMeta {
                    id: "dup",
                    name_en: "Dup",
                    name_zh: "重复",
                    required_tools: &[],
                    required_capabilities: &[],
                    modifies_user_files: false,
                },
                reconciled: Arc::default(),
                events: Arc::default(),
                undone: Arc::default(),
                pending: false,
                health: Vec::new(),
            })
        };
        registry.register(make());
        registry.register(make());
    }
}
