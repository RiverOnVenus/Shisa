use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};

use proptest::prelude::*;

use super::plasma::Groups;
use super::*;

const BEFORE: &str = "# keep original formatting\r\n[Applications][chat]\r\n ShowPopups = yes\r\nShowBadges=false\r\nSeen=true\r\n";
const LATER_APP: &str = "\n# New application\n[Applications][zzz]\nSeen=true\n";

struct Fixture {
    _root: tempfile::TempDir,
    recovery: Recovery,
    config: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let config_dir = root.path().join("config");
        fs::create_dir(&config_dir).unwrap();
        Self {
            recovery: Recovery {
                dir: root.path().join("state/shisa/notifications"),
                plasma: Plasma::new(config_dir.clone()),
            },
            _root: root,
            config: config_dir.join("plasmanotifyrc"),
        }
    }

    fn write(&self, text: &str, mode: u32) {
        fs::write(&self.config, text).unwrap();
        fs::set_permissions(&self.config, fs::Permissions::from_mode(mode)).unwrap();
    }

    fn sync(&self, hidden: &[&str]) -> io::Result<bool> {
        let ids = |ids: &[&str]| ids.iter().map(|id| id.to_string()).collect();
        self.recovery
            .sync(Journal::open(&self.recovery.dir)?, &ids(hidden))
    }

    fn journal(&self) -> Journal {
        Journal::open(&self.recovery.dir).unwrap()
    }

    fn current(&self) -> Image {
        self.recovery.plasma.read().unwrap()
    }
}

proptest! {
    #[test]
    fn only_the_latest_window_read_can_change_notifications(
        reads in prop::collection::vec((any::<u16>(), 0usize..4, any::<bool>()), 2..24),
    ) {
        let coverages = [Coverage::Disabled, Coverage::Partial, Coverage::Complete, Coverage::Unconfirmed];
        let mut deliveries: Vec<_> = reads.iter().enumerate().collect();
        deliveries.sort_by_key(|(_, (delivery, _, _))| *delivery);
        let mut concealer = Concealer::default();
        let mut applied = Vec::new();

        for (delivered, &(index, &(_, coverage, failed))) in deliveries.iter().enumerate() {
            let read = index as u64 + 1;
            concealer.sync(read, || {
                applied.push(index);
                if failed {
                    Err(io::Error::other("notification write failed"))
                } else {
                    Ok(coverages[coverage])
                }
            });

            let newest = deliveries[..=delivered].iter().map(|(index, _)| *index).max().unwrap();
            prop_assert_eq!(applied.last().copied(), Some(newest));
            let (_, coverage, failed) = reads[newest];
            let expected = if failed { Coverage::Unconfirmed } else { coverages[coverage] };
            prop_assert_eq!(concealer.coverage, expected);
        }
        prop_assert!(applied.windows(2).all(|pair| pair[0] < pair[1]));
    }
}

#[test]
fn status_names_the_config_file_even_before_it_exists() {
    let fixture = Fixture::new();
    let status = fixture.recovery.status().unwrap();
    assert_eq!(Path::new(&status.config_path), fixture.config);
    assert!(!status.undo_pending);
}

#[test]
fn field_restore_respects_edits_and_keeps_the_first_snapshot_across_cycles() {
    if !plasma::editor_available() {
        return;
    }
    let fixture = Fixture::new();
    fixture.write(BEFORE, 0o640);
    let before = fixture.current();
    assert!(fixture.sync(&["chat"]).unwrap());
    let journal = fixture.journal();
    assert_eq!(journal.read_snapshot().unwrap(), Some(before.clone()));
    let originals = &journal.state.apps["chat"];
    assert_eq!(originals["ShowPopups"].value(), Some("yes"));
    assert_eq!(originals["ShowInHistory"].value(), None);
    assert!(!originals.contains_key("ShowBadges"));
    drop(journal);

    let user_edit = String::from_utf8(fixture.current().bytes)
        .unwrap()
        .replace("ShowPopups = false", "ShowPopups = true");
    fixture.write(
        &format!("{user_edit}\n[Notifications]\nCriticalPopupsInDoNotDisturbMode=false\n"),
        0o640,
    );
    assert!(!fixture.sync(&["chat", "mail"]).unwrap());
    assert_eq!(
        fixture.journal().read_snapshot().unwrap(),
        Some(before.clone())
    );
    assert_eq!(
        fixture.current().groups().unwrap()["chat"]["ShowPopups"],
        "true"
    );

    fixture.sync(&[]).unwrap();
    let restored = fixture.current();
    let groups = restored.groups().unwrap();
    assert_eq!(groups["chat"]["ShowPopups"], "true");
    assert_eq!(groups["chat"]["ShowBadges"], "false");
    assert!(!groups["chat"].contains_key("ShowInHistory"));
    assert!(
        restored
            .bytes
            .windows(b"[Notifications]".len())
            .any(|part| part == b"[Notifications]")
    );
    fixture.sync(&["mail"]).unwrap();
    assert_eq!(fixture.journal().read_snapshot().unwrap(), Some(before));
}

#[test]
fn undo_preserves_a_new_application_and_later_field_edits() {
    if !plasma::editor_available() {
        return;
    }
    let fixture = Fixture::new();
    fixture.write(&BEFORE.replace(" = yes", " = true"), 0o640);
    fixture.sync(&["chat", "mail"]).unwrap();

    let hidden = String::from_utf8(fixture.current().bytes).unwrap();
    let edited = hidden
        .split("[Applications][mail]")
        .next()
        .unwrap()
        .replace("ShowPopups = false", "ShowPopups = true");
    fixture.write(&format!("{edited}{LATER_APP}"), 0o600);
    assert!(!fixture.sync(&["chat", "mail"]).unwrap());
    let groups = fixture.current().groups().unwrap();
    assert_eq!(groups["chat"]["ShowPopups"], "true");
    assert!(!groups.contains_key("mail"));

    fixture.recovery.reset(|| Ok(())).unwrap();
    let result = fixture.current();
    assert_eq!(result.mode, Some(0o600));
    assert_eq!(
        result.bytes,
        format!("{}{LATER_APP}", BEFORE.replace(" = yes", " = true")).as_bytes()
    );
}

#[test]
fn undo_keeps_a_file_created_during_hiding_when_it_was_originally_absent() {
    if !plasma::editor_available() {
        return;
    }
    for later in ["", LATER_APP] {
        let fixture = Fixture::new();
        fixture.sync(&["chat"]).unwrap();
        assert!(
            fixture
                .recovery
                .status()
                .unwrap()
                .snapshot_originally_absent
        );
        let hidden = String::from_utf8(fixture.current().bytes).unwrap();
        fixture.write(&format!("{hidden}{later}"), 0o600);
        fixture.recovery.reset(|| Ok(())).unwrap();
        assert_eq!(
            fs::read_to_string(&fixture.config).unwrap(),
            format!("[Applications][chat]\n{later}")
        );
    }
}

#[test]
fn undo_retires_the_backup_after_a_refresh_recovered_the_fields() {
    if !plasma::editor_available() {
        return;
    }
    let fixture = Fixture::new();
    fixture.write(BEFORE, 0o640);
    fixture.sync(&["chat"]).unwrap();
    fixture.sync(&[]).unwrap();
    fixture.write(&format!("{BEFORE}{LATER_APP}"), 0o600);
    let after_refresh = fixture.current();
    let inode = fs::metadata(&fixture.config).unwrap().ino();
    assert!(fixture.journal().state.apps.is_empty());
    assert!(fixture.recovery.status().unwrap().undo_pending);

    fixture.recovery.reset(|| Ok(())).unwrap();
    assert_eq!(fixture.current(), after_refresh);
    assert_eq!(fs::metadata(&fixture.config).unwrap().ino(), inode);
    assert!(!fixture.recovery.status().unwrap().undo_pending);
    assert!(fs::read_dir(&fixture.recovery.dir).unwrap().all(|entry| {
        !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with("snapshot")
    }));

    fixture.sync(&["mail"]).unwrap();
    assert_eq!(
        fixture.journal().read_snapshot().unwrap(),
        Some(after_refresh)
    );
}

#[test]
fn undo_retires_entries_without_rewriting_an_already_restored_file() {
    if !plasma::editor_available() {
        return;
    }
    let fixture = Fixture::new();
    fixture.write(BEFORE, 0o640);
    fixture.sync(&["chat"]).unwrap();
    fixture.write(&format!("{BEFORE}{LATER_APP}"), 0o640);
    let restored = fixture.current();
    let inode = fs::metadata(&fixture.config).unwrap().ino();
    assert!(!fixture.journal().state.apps.is_empty());

    fixture.recovery.reset(|| Ok(())).unwrap();
    assert_eq!(fixture.current(), restored);
    assert_eq!(fs::metadata(&fixture.config).unwrap().ino(), inode);
    assert!(fixture.journal().state.apps.is_empty());
}

#[test]
fn reset_requires_notification_hiding_to_be_off_and_keeps_the_file_when_refused() {
    if !plasma::editor_available() {
        return;
    }
    let fixture = Fixture::new();
    fixture.write(BEFORE, 0o640);
    let original = fixture.current();
    fixture.sync(&["chat"]).unwrap();
    let hidden = fixture.current();
    assert!(
        fixture
            .recovery
            .reset(|| Err(invalid("still enabled")))
            .is_err()
    );
    assert_eq!(fixture.current(), hidden);
    assert_eq!(fixture.journal().read_snapshot().unwrap(), Some(original));
}

#[test]
fn corrupt_private_records_stop_file_changes() {
    if !plasma::editor_available() {
        return;
    }
    for file in ["manifest.toml", "state-0.toml"] {
        let fixture = Fixture::new();
        fixture.write(BEFORE, 0o640);
        fixture.sync(&["chat"]).unwrap();
        let hidden = fixture.current();
        let record = fixture.recovery.dir.join(file);
        if file == "state-0.toml" {
            let text = fs::read_to_string(&record).unwrap();
            let corrupt = text.replace("value = \"yes\"", "value = \"true\"");
            assert_ne!(text, corrupt);
            fs::write(&record, corrupt).unwrap();
        } else {
            fs::write(&record, b"corrupt!").unwrap();
        }
        assert!(fixture.sync(&["mail"]).is_err(), "{file}");
        assert!(fixture.recovery.reset(|| Ok(())).is_err(), "{file}");
        assert_eq!(fixture.current(), hidden, "{file}");
    }
}

#[test]
fn undo_can_use_an_intact_journal_without_the_snapshot() {
    if !plasma::editor_available() {
        return;
    }
    for missing in [true, false] {
        let fixture = Fixture::new();
        fixture.write(BEFORE, 0o640);
        fixture.sync(&["chat"]).unwrap();
        let snapshot = fixture.recovery.dir.join("snapshot-0");
        if missing {
            fs::remove_file(&snapshot).unwrap();
        } else {
            fs::write(&snapshot, b"corrupt!").unwrap();
        }
        let status = fixture.recovery.status().unwrap();
        assert!(!status.snapshot_available);
        assert!(status.undo_pending);
        fixture.recovery.reset(|| Ok(())).unwrap();
        assert_eq!(fixture.current().bytes, BEFORE.as_bytes());
    }
}

#[test]
fn abandoned_shisa_kconfig_lock_can_be_recovered() {
    let fixture = Fixture::new();
    let path = fixture.config.with_extension("lock");
    fs::write(
        &path,
        "12345\nshisa-agent\nhost\n\nboot\nshisa-notifications\n",
    )
    .unwrap();
    let lock = fixture.recovery.plasma.lock().unwrap();
    assert!(path.exists());
    drop(lock);
    assert!(!path.exists());
}

#[test]
fn non_regular_or_linked_plasma_config_is_rejected() {
    let fixture = Fixture::new();
    let previous = fixture.config.with_extension("previous");
    fs::write(&previous, BEFORE).unwrap();
    std::os::unix::fs::symlink(&previous, &fixture.config).unwrap();
    assert!(fixture.sync(&["chat"]).is_err());
    assert_eq!(fs::read(&previous).unwrap(), BEFORE.as_bytes());
    assert!(fixture.journal().read_snapshot().unwrap().is_none());
}

#[test]
fn an_interrupted_concealment_is_finished_on_the_next_pass() {
    if !plasma::editor_available() {
        return;
    }
    let fixture = Fixture::new();
    fixture.write(BEFORE, 0o640);
    // The journal write landed, but the process exited before the replacing
    // commit, so the file still shows the original values.
    let mut journal = fixture.journal();
    journal.state.apps.insert(
        "chat".to_owned(),
        BTreeMap::from([
            (
                "ShowPopups".to_owned(),
                Original::Value {
                    value: "yes".to_owned(),
                },
            ),
            ("ShowInHistory".to_owned(), Original::Absent),
        ]),
    );
    journal.state.pending_hide = Some(PendingHide {
        before: fixture.current().fingerprint(),
        apps: ["chat".into()].into(),
    });
    journal.new_cycle(&fixture.current()).unwrap();
    drop(journal);

    assert!(fixture.sync(&["chat"]).unwrap());
    let groups = fixture.current().groups().unwrap();
    assert_eq!(groups["chat"]["ShowPopups"], "false");
    assert_eq!(groups["chat"]["ShowInHistory"], "false");
    assert_eq!(groups["chat"]["ShowBadges"], "false");
}

#[test]
fn a_user_edit_after_an_interrupted_concealment_is_left_alone() {
    if !plasma::editor_available() {
        return;
    }
    let fixture = Fixture::new();
    fixture.write(&BEFORE.replace(" = yes", " = true"), 0o640);
    let original = fixture.current();
    fixture.sync(&["chat"]).unwrap();
    let hidden = String::from_utf8(fixture.current().bytes).unwrap();
    let mut journal = fixture.journal();
    journal.state.pending_hide = Some(PendingHide {
        before: original.fingerprint(),
        apps: ["chat".into()].into(),
    });
    journal.save().unwrap();
    drop(journal);
    fixture.write(
        &hidden.replace("ShowPopups = false", "ShowPopups = true"),
        0o640,
    );

    assert!(!fixture.sync(&["chat"]).unwrap());
    assert_eq!(
        fixture.current().groups().unwrap()["chat"]["ShowPopups"],
        "true"
    );
}

fn recordable_value() -> impl Strategy<Value = String> {
    prop_oneof![
        prop::sample::select(vec![
            "true", "false", "1", "0", "yes", "no", "on", "off", "True", "False", "YES", "NO",
            "On", "Off",
        ])
        .prop_map(str::to_owned),
        proptest::string::string_regex("[A-Za-z0-9]{1,16}").unwrap(),
    ]
}

proptest! {
    /// A refresh while an app stays hidden used to turn a switch the user had
    /// changed back off, and the restore then brought back the older value.
    /// Only a field that still holds Shisa's own `false` may be restored.
    #[test]
    fn a_restore_never_overwrites_a_value_the_user_changed(
        original in prop::option::of(recordable_value()),
        current in prop_oneof![
            Just(HIDDEN.to_owned()),
            recordable_value(),
        ],
    ) {
        let original = Original::from_value(original);
        let apps = BTreeMap::from([(
            "chat".to_owned(),
            BTreeMap::from([("ShowPopups".to_owned(), original.clone())]),
        )]);
        let groups: Groups = BTreeMap::from([(
            "chat".to_owned(),
            BTreeMap::from([("ShowPopups".to_owned(), current.clone())]),
        )]);
        let (restored, edits) = field_plan(&apps, &groups, |_| true);
        prop_assert_eq!(restored, vec!["chat".to_owned()]);
        match edits.get("chat").and_then(|fields| fields.get("ShowPopups")) {
            None => {
                prop_assert!(
                    !(current == HIDDEN && original.value() != Some(HIDDEN)),
                    "a hidden field with a different original must be restored"
                );
            }
            Some(value) => {
                prop_assert_eq!(current.as_str(), HIDDEN);
                prop_assert_ne!(original.value(), Some(HIDDEN));
                prop_assert_eq!(value.as_deref(), original.value());
            }
        }
    }
}

#[test]
fn mixed_notification_settings_report_partial_coverage() {
    let apps = ["chat".into(), "mail".into()];
    let enabled = HashSet::from(["chat".into()]);
    assert_eq!(
        Coverage::confirmed(&apps, &enabled, true),
        Coverage::Partial
    );
    assert_eq!(
        Coverage::confirmed(&apps, &enabled, false),
        Coverage::Unconfirmed
    );
    assert_eq!(
        Coverage::confirmed(&apps, &HashSet::new(), true),
        Coverage::Disabled
    );
    assert_eq!(
        Coverage::confirmed(&apps[..1], &enabled, true),
        Coverage::Complete
    );
}

#[test]
fn a_muted_app_stays_hidden_while_its_window_is_allowed() {
    let protected = vec!["chat".to_owned()];
    let allowed = vec!["chat".to_owned()];
    let modes = [("chat".to_owned(), true)];
    let (hidden, enabled) = hidden_apps(&protected, &allowed, &modes);
    assert_eq!(hidden, HashSet::from(["chat".to_owned()]));
    assert_eq!(enabled, HashSet::from(["chat".to_owned()]));
    let (hidden, _) = hidden_apps(&protected, &[], &modes);
    assert_eq!(hidden, HashSet::from(["chat".to_owned()]));
}

#[test]
fn with_windows_hides_only_while_the_window_is_not_allowed() {
    let protected = vec!["chat".to_owned()];
    let modes = [("chat".to_owned(), false)];
    let (hidden, enabled) = hidden_apps(&protected, &["chat".to_owned()], &modes);
    assert!(hidden.is_empty());
    assert_eq!(enabled, HashSet::from(["chat".to_owned()]));
    let (hidden, _) = hidden_apps(&protected, &[], &modes);
    assert_eq!(hidden, HashSet::from(["chat".to_owned()]));
}

#[test]
fn both_flags_mean_always_and_an_unprotected_app_is_ignored() {
    let protected = vec!["chat".to_owned()];
    let allowed = vec!["chat".to_owned()];
    let modes = [("chat".to_owned(), true), ("other".to_owned(), true)];
    let (hidden, enabled) = hidden_apps(&protected, &allowed, &modes);
    assert_eq!(hidden, HashSet::from(["chat".to_owned()]));
    assert_eq!(
        enabled,
        HashSet::from(["chat".to_owned(), "other".to_owned()])
    );
}

#[test]
fn turning_mute_off_restores_an_allowed_window() {
    let protected = vec!["chat".to_owned()];
    let allowed = vec!["chat".to_owned()];
    let (hidden, enabled) = hidden_apps(&protected, &allowed, &[("chat".to_owned(), false)]);
    assert!(hidden.is_empty());
    assert_eq!(enabled, HashSet::from(["chat".to_owned()]));
}

#[test]
fn always_hiding_counts_as_enabled_coverage() {
    let protected = vec!["chat".to_owned()];
    let (hidden, enabled) = hidden_apps(
        &protected,
        &["chat".to_owned()],
        &[("chat".to_owned(), true)],
    );
    assert_eq!(hidden, HashSet::from(["chat".to_owned()]));
    assert_eq!(
        Coverage::confirmed(&protected, &enabled, true),
        Coverage::Complete
    );
}
