use shisa_core::dbus::FolderStatus;
use shisa_core::error::{ErrorCode, ShisaError};
use shisa_core::files::{WriteDurability, read_small_text, write_atomic};
use shisad::folders::{LIMIT, MAX_PATH, valid_path};
use std::fs;
use std::io::{self, Error, ErrorKind};
use std::path::Path;

#[cfg(test)]
mod tests;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    pub filesystem: u64,
    pub inode: u64,
    pub birth: i64,
}

#[derive(Debug)]
pub struct Entry {
    pub path: String,
    pub id: Identity,
    pub slot: usize,
}

pub trait Mounts {
    fn identify(&self, path: &str) -> io::Result<Identity>;
    fn locked(&self, entry: &Entry) -> io::Result<bool>;
    fn change(&self, entry: &Entry, lock: bool) -> io::Result<()>;
    fn release(&self, entry: &Entry) -> io::Result<()>;
}

pub struct Registry<'a> {
    file: &'a Path,
    entries: Vec<Entry>,
}

fn invalid() -> Error {
    Error::other(ShisaError::from_code(ErrorCode::FolderRegistryInvalid))
}

impl<'a> Registry<'a> {
    pub fn load(file: &'a Path) -> io::Result<Self> {
        let mut registry = Self {
            file,
            entries: Vec::new(),
        };
        let limit = (LIMIT * (MAX_PATH + 96)) as u64;
        let text = match read_small_text(file, limit, |_, _| Ok(())) {
            Ok(text) => text,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(registry),
            Err(error) => return Err(error),
        };
        for line in text.lines() {
            let mut fields = line.split('\t');
            let mut next = || fields.next().ok_or_else(invalid);
            let entry = Entry {
                slot: next()?.parse().map_err(|_| invalid())?,
                id: Identity {
                    filesystem: next()?.parse().map_err(|_| invalid())?,
                    inode: next()?.parse().map_err(|_| invalid())?,
                    birth: next()?.parse().map_err(|_| invalid())?,
                },
                path: next()?.into(),
            };
            if fields.next().is_some()
                || entry.slot >= LIMIT
                || !valid_path(&entry.path)
                || registry
                    .entries
                    .iter()
                    .any(|other| other.slot == entry.slot)
            {
                return Err(invalid());
            }
            registry.check_overlap(&entry.path)?;
            registry.entries.push(entry);
        }
        Ok(registry)
    }

    fn check_overlap(&self, path: &str) -> io::Result<()> {
        if self.entries.iter().any(|other| {
            Path::new(path).starts_with(&other.path) || Path::new(&other.path).starts_with(path)
        }) {
            return Err(Error::other(ShisaError::from_code(
                ErrorCode::FolderAlreadyProtected,
            )));
        }
        Ok(())
    }

    fn save(&self) -> io::Result<()> {
        if self.entries.is_empty() {
            fs::remove_file(self.file)?;
        } else {
            let mut text = String::new();
            for entry in &self.entries {
                let Identity {
                    filesystem,
                    inode,
                    birth,
                } = entry.id;
                text.push_str(&format!(
                    "{}\t{filesystem}\t{inode}\t{birth}\t{}\n",
                    entry.slot, entry.path
                ));
            }
            write_atomic(
                self.file,
                &self.file.with_extension("new"),
                text.as_bytes(),
                WriteDurability::SyncFile,
            )?;
        }
        fs::File::open(self.file.parent().ok_or_else(invalid)?)?.sync_all()
    }

    pub fn apply(
        &mut self,
        mounts: &impl Mounts,
        action: &str,
        path: &str,
    ) -> io::Result<Vec<FolderStatus>> {
        if action == "list" {
            return Ok(self
                .entries
                .iter()
                .map(|entry| {
                    let status = match mounts.locked(entry) {
                        Ok(true) => "locked",
                        Ok(false) => "unlocked",
                        Err(_) => "unavailable",
                    };
                    FolderStatus {
                        path: entry.path.clone(),
                        state: status.into(),
                    }
                })
                .collect());
        }
        if matches!(action, "lock-all" | "release-all") {
            let mut failed = 0;
            for entry in &self.entries {
                let result = if action == "lock-all" {
                    mounts.change(entry, true)
                } else {
                    mounts.release(entry)
                };
                if result.is_err() {
                    failed += 1;
                }
            }
            if failed != 0 {
                return Err(Error::other(ShisaError::new(
                    ErrorCode::FolderLockAllFailed,
                    format!("{action} failed for {failed} folder(s)"),
                )));
            }
            return Ok(Vec::new());
        }
        if !valid_path(path) {
            return Err(Error::other(ShisaError::from_code(
                ErrorCode::FolderInvalidPath,
            )));
        }
        if action == "protect" {
            self.check_overlap(path)?;
            let slot = (0..LIMIT)
                .find(|slot| self.entries.iter().all(|entry| entry.slot != *slot))
                .ok_or_else(|| Error::other(ShisaError::from_code(ErrorCode::FolderTooMany)))?;
            let id = mounts.identify(path)?;
            self.entries.push(Entry {
                path: path.into(),
                id,
                slot,
            });
            self.save()?;
            let entry = self.entries.last().ok_or_else(invalid)?;
            mounts.change(entry, true).map_err(|error| {
                Error::other(ShisaError::new(
                    ErrorCode::FolderLockFailed,
                    format!("folder registered but lock failed: {error}"),
                ))
            })?;
            return Ok(Vec::new());
        }
        let index = self
            .entries
            .iter()
            .position(|entry| entry.path == path)
            .ok_or_else(|| Error::other(ShisaError::from_code(ErrorCode::FolderNotProtected)))?;
        let entry = &self.entries[index];
        match action {
            "lock" => mounts.change(entry, true)?,
            "unlock" => mounts.change(entry, false)?,
            "unprotect" => {
                mounts.release(entry)?;
                self.entries.remove(index);
                self.save()?;
            }
            _ => {
                return Err(Error::other(ShisaError::from_code(
                    ErrorCode::FolderUnknownAction,
                )));
            }
        }
        Ok(Vec::new())
    }
}
