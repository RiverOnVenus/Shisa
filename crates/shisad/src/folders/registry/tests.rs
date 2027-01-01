use super::*;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

const FIRST: &str = "/home/user/Private videos";
const SECOND: &str = "/home/user/Private videos 2";

#[derive(Default)]
struct Fake {
    identities: RefCell<HashMap<String, u64>>,
    mounted: RefCell<HashSet<usize>>,
    blocked: RefCell<HashSet<usize>>,
}

impl Mounts for Fake {
    fn identify(&self, path: &str) -> io::Result<Identity> {
        let inode = self.identities.borrow().get(path).copied().unwrap_or(22);
        Ok(Identity {
            filesystem: 1,
            inode,
            birth: 42,
        })
    }

    fn locked(&self, entry: &Entry) -> io::Result<bool> {
        if self.identify(&entry.path)? != entry.id || self.blocked.borrow().contains(&entry.slot) {
            return Err(Error::other("unavailable"));
        }
        Ok(self.mounted.borrow().contains(&entry.slot))
    }

    fn change(&self, entry: &Entry, lock: bool) -> io::Result<()> {
        self.locked(entry)?;
        if lock {
            self.mounted.borrow_mut().insert(entry.slot);
        } else {
            self.mounted.borrow_mut().remove(&entry.slot);
        }
        Ok(())
    }

    fn release(&self, entry: &Entry) -> io::Result<()> {
        if self.mounted.borrow().contains(&entry.slot) {
            self.change(entry, false)?;
        }
        Ok(())
    }
}

fn with_registry(name: &str, run: impl FnOnce(&Path, &Fake)) {
    let directory =
        std::env::temp_dir().join(format!("shisa-folders-{name}-{}", std::process::id()));
    fs::create_dir(&directory).unwrap();
    run(&directory.join("1000"), &Fake::default());
    fs::remove_dir_all(directory).unwrap();
}

#[test]
fn folder_state_survives_restart_without_changing_the_path() {
    with_registry("restart", |file, fake| {
        for action in ["protect", "lock", "unlock", "unlock"] {
            Registry::load(file)
                .unwrap()
                .apply(fake, action, FIRST)
                .unwrap();
        }
        let mut registry = Registry::load(file).unwrap();
        assert_eq!(
            registry.apply(fake, "list", "").unwrap(),
            [FolderStatus {
                path: FIRST.into(),
                state: "unlocked".into(),
            }]
        );
        registry.apply(fake, "lock-all", "").unwrap();
        assert_eq!(
            registry.apply(fake, "list", "").unwrap(),
            [FolderStatus {
                path: FIRST.into(),
                state: "locked".into(),
            }]
        );
        registry.apply(fake, "release-all", "").unwrap();
        assert!(fake.mounted.borrow().is_empty());
        registry.apply(fake, "unprotect", FIRST).unwrap();
        assert!(!file.exists());
    });
}

#[test]
fn invalid_paths_and_overlaps_do_not_replace_a_registration() {
    with_registry("overlap", |file, fake| {
        let mut registry = Registry::load(file).unwrap();
        registry.apply(fake, "protect", FIRST).unwrap();
        for invalid in [
            FIRST,
            "/home/user",
            "/home/user/Private videos/sub",
            "/home/./user",
            "/",
            "/bad\tpath",
            "/bad\npath",
            "../path",
            "/home//test",
            "/home/../user",
        ] {
            assert!(registry.apply(fake, "protect", invalid).is_err());
        }
        registry.apply(fake, "protect", SECOND).unwrap();
        assert_eq!(Registry::load(file).unwrap().entries.len(), 2);
        fs::write(file, "0\t1\t2\t3\t/home/../root\n").unwrap();
        assert!(Registry::load(file).is_err());
    });
}

#[test]
fn global_lock_continues_after_failure_and_reports_partial_results() {
    with_registry("partial", |file, fake| {
        let mut registry = Registry::load(file).unwrap();
        fake.blocked.borrow_mut().insert(0);
        assert!(registry.apply(fake, "protect", FIRST).is_err());
        let mut registry = Registry::load(file).unwrap();
        registry.apply(fake, "protect", SECOND).unwrap();
        registry.apply(fake, "unlock", SECOND).unwrap();
        assert!(registry.apply(fake, "lock-all", "").is_err());
        assert_eq!(
            registry.apply(fake, "list", "").unwrap(),
            [
                FolderStatus {
                    path: FIRST.into(),
                    state: "unavailable".into(),
                },
                FolderStatus {
                    path: SECOND.into(),
                    state: "locked".into(),
                },
            ]
        );
    });
}

#[test]
fn replaced_path_cannot_receive_a_mount_or_lose_an_active_registration() {
    with_registry("replace", |file, fake| {
        let mut registry = Registry::load(file).unwrap();
        registry.apply(fake, "protect", FIRST).unwrap();
        fake.identities.borrow_mut().insert(FIRST.into(), 23);
        for action in ["lock", "unlock", "unprotect"] {
            assert!(registry.apply(fake, action, FIRST).is_err());
        }
        assert_eq!(*fake.mounted.borrow(), HashSet::from([0]));
        fake.mounted.borrow_mut().clear();
        assert!(registry.apply(fake, "lock", FIRST).is_err());
        registry.apply(fake, "unprotect", FIRST).unwrap();
        assert!(!file.exists());
    });
}
