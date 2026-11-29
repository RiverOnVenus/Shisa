use std::fs;
use std::os::unix::fs::PermissionsExt;

use super::*;

const BEFORE: &str = "# keep original formatting\r\n[Applications][chat]\r\n ShowPopups = yes\r\nShowBadges=false\r\nSeen=true\r\n";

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
            .sync(Journal::open(&self.recovery.dir)?, &ids(hidden), true)
    }

    fn journal(&self) -> Journal {
        Journal::open(&self.recovery.dir).unwrap()
    }

    fn current(&self) -> Image {
        self.recovery.plasma.read().unwrap()
    }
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
    assert_eq!(journal.snapshot.as_ref(), Some(&before));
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
    assert_eq!(fixture.journal().snapshot.as_ref(), Some(&before));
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
    assert_eq!(fixture.journal().snapshot.as_ref(), Some(&before));
}

#[test]
fn reset_restores_the_first_file_or_absence_and_allows_a_fresh_backup() {
    if !plasma::editor_available() {
        return;
    }
    for original_exists in [true, false] {
        let fixture = Fixture::new();
        if original_exists {
            fixture.write(BEFORE, 0o640);
        }
        let original = fixture.current();
        fixture.sync(&["chat"]).unwrap();
        fixture.sync(&[]).unwrap();
        fixture.sync(&["mail"]).unwrap();
        fixture.write(
            "[Notifications]\nCriticalPopupsInDoNotDisturbMode=true\n",
            0o600,
        );
        fixture.recovery.reset(|| Ok(())).unwrap();
        assert_eq!(fixture.current(), original);
        assert!(fixture.journal().snapshot.is_none());
        assert!(fixture.journal().state.apps.is_empty());
        assert!(fs::read_dir(&fixture.recovery.dir).unwrap().all(|entry| {
            !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with("snapshot")
        }));

        fixture.write(
            "[Notifications]\nCriticalPopupsInDoNotDisturbMode=false\n",
            0o600,
        );
        let new_original = fixture.current();
        fixture.sync(&["mail"]).unwrap();
        assert_eq!(fixture.journal().snapshot, Some(new_original));
    }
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
    assert_eq!(fixture.journal().snapshot.as_ref(), Some(&original));
}

#[test]
fn corrupt_private_records_stop_file_changes() {
    if !plasma::editor_available() {
        return;
    }
    for file in ["manifest.toml", "state-0.toml", "snapshot-0"] {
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
    assert!(fixture.journal().snapshot.is_none());
}

/// The group 0.1.10 left while `chat` was hidden.
const LEGACY: &str = "[Applications][chat]\nShisaSaved=ShowPopups:yes,ShowInHistory:default,ShowBadges:default\nShowPopups=false\nShowInHistory=false\nShowBadges=false\nSeen=true\n";

#[test]
fn a_legacy_record_migrates_into_the_journal_and_a_rebuilt_backup() {
    if !plasma::editor_available() {
        return;
    }
    let fixture = Fixture::new();
    fixture.write(LEGACY, 0o640);
    assert!(fixture.sync(&["chat"]).unwrap());

    let journal = fixture.journal();
    let snapshot = journal.snapshot.clone().expect("rebuilt backup");
    let text = String::from_utf8(snapshot.bytes.clone()).unwrap();
    assert!(!text.contains("ShisaSaved"));
    assert!(text.contains("ShowPopups=yes"));
    assert!(!text.contains("ShowInHistory"));
    assert!(!text.contains("ShowBadges"));
    assert!(text.contains("Seen=true"));
    assert_eq!(
        journal.state.apps["chat"]["ShowPopups"].value(),
        Some("yes")
    );
    assert_eq!(journal.state.apps["chat"]["ShowInHistory"].value(), None);
    drop(journal);

    // The app is still hidden, so its switches stay off and the old key is gone.
    let live = fixture.current();
    let groups = live.groups().unwrap();
    assert!(!groups["chat"].contains_key("ShisaSaved"));
    assert_eq!(groups["chat"]["ShowPopups"], "false");

    // Unlocking restores the recorded values and keeps the rebuilt backup.
    assert!(fixture.sync(&[]).unwrap());
    let restored = fixture.current();
    let groups = restored.groups().unwrap();
    assert_eq!(groups["chat"]["ShowPopups"], "yes");
    assert!(!groups["chat"].contains_key("ShowInHistory"));
    assert!(!groups["chat"].contains_key("ShowBadges"));
    assert_eq!(fixture.journal().snapshot, Some(snapshot.clone()));

    fixture.recovery.reset(|| Ok(())).unwrap();
    assert_eq!(fixture.current(), snapshot);
}

#[test]
fn a_direct_reset_migrates_a_legacy_record_before_restoring() {
    if !plasma::editor_available() {
        return;
    }
    let fixture = Fixture::new();
    fixture.write(LEGACY, 0o640);
    fixture.recovery.reset(|| Ok(())).unwrap();
    let restored = fixture.current();
    let groups = restored.groups().unwrap();
    assert_eq!(groups["chat"]["ShowPopups"], "yes");
    assert!(!groups["chat"].contains_key("ShowInHistory"));
    assert!(!groups["chat"].contains_key("ShowBadges"));
    assert!(!groups["chat"].contains_key("ShisaSaved"));
    let journal = fixture.journal();
    assert!(journal.snapshot.is_none());
    assert!(journal.state.apps.is_empty());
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
    fixture.write(BEFORE, 0o640);
    let mut journal = fixture.journal();
    journal.state.apps.insert(
        "chat".to_owned(),
        BTreeMap::from([(
            "ShowPopups".to_owned(),
            Original::Value {
                value: "yes".to_owned(),
            },
        )]),
    );
    journal.new_cycle(&fixture.current()).unwrap();
    drop(journal);
    fixture.write(
        &String::from_utf8(fixture.current().bytes)
            .unwrap()
            .replace("ShowPopups = yes", "ShowPopups = true"),
        0o640,
    );

    assert!(!fixture.sync(&["chat"]).unwrap());
    assert_eq!(
        fixture.current().groups().unwrap()["chat"]["ShowPopups"],
        "true"
    );
}
