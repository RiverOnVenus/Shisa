use crate::registry::{Entry, Identity, Mounts};
use shisa_core::error::{ErrorCode, ShisaError};
use shisad::folders::STORE;
use std::ffi::CString;
use std::fs::{DirBuilder, File, OpenOptions};
use std::io::{self, Error, ErrorKind};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::Path;

pub struct Linux {
    pub uid: u32,
}

fn descriptor(file: &File) -> CString {
    CString::new(format!("/proc/self/fd/{}", file.as_raw_fd())).unwrap()
}

fn checked(result: i32) -> io::Result<()> {
    if result < 0 {
        Err(Error::last_os_error())
    } else {
        Ok(())
    }
}

fn stat(file: &File) -> io::Result<libc::statx> {
    let mut stat = unsafe { std::mem::zeroed() };
    checked(unsafe {
        libc::statx(
            file.as_raw_fd(),
            c"".as_ptr(),
            libc::AT_EMPTY_PATH,
            libc::STATX_BASIC_STATS | libc::STATX_MNT_ID | libc::STATX_BTIME,
            &mut stat,
        )
    })?;
    if stat.stx_mask & libc::STATX_MNT_ID == 0 {
        return Err(Error::other("mount identity unavailable"));
    }
    Ok(stat)
}

fn filesystem(file: &File) -> io::Result<libc::statfs> {
    let mut fs = unsafe { std::mem::zeroed() };
    checked(unsafe { libc::fstatfs(file.as_raw_fd(), &mut fs) })?;
    Ok(fs)
}

fn identity(file: &File) -> io::Result<Identity> {
    let stat = stat(file)?;
    if stat.stx_mask & libc::STATX_BTIME == 0 {
        return Err(Error::other("folder creation time unavailable"));
    }
    let fs = filesystem(file)?;
    let filesystem = if fs.f_type == libc::BTRFS_SUPER_MAGIC {
        unsafe { std::mem::transmute::<libc::fsid_t, u64>(fs.f_fsid) }
    } else {
        file.metadata()?.dev()
    };
    Ok(Identity {
        filesystem,
        inode: stat.stx_ino,
        birth: stat
            .stx_btime
            .tv_sec
            .wrapping_mul(1_000_000_000)
            .wrapping_add(stat.stx_btime.tv_nsec.into()),
    })
}

fn supported(file: &File) -> io::Result<()> {
    if matches!(
        filesystem(file)?.f_type,
        libc::EXT4_SUPER_MAGIC
            | libc::BTRFS_SUPER_MAGIC
            | libc::XFS_SUPER_MAGIC
            | libc::F2FS_SUPER_MAGIC
    ) {
        Ok(())
    } else {
        Err(Error::other(ShisaError::from_code(
            ErrorCode::FolderUnsupportedFs,
        )))
    }
}

fn open_directory(parent: &File, name: &str) -> io::Result<File> {
    if matches!(name, "" | "." | "..") || name.contains('/') {
        return Err(Error::other("invalid folder component"));
    }
    let name = CString::new(name)?;
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            name.as_ptr(),
            libc::O_PATH | libc::O_CLOEXEC | libc::O_DIRECTORY | libc::O_NOFOLLOW,
        )
    };
    checked(fd)?;
    Ok(unsafe { File::from_raw_fd(fd) })
}

fn mount(source: &File, target: &File) -> io::Result<()> {
    checked(unsafe {
        libc::mount(
            descriptor(source).as_ptr(),
            descriptor(target).as_ptr(),
            std::ptr::null(),
            libc::MS_BIND,
            std::ptr::null(),
        )
    })
}

fn detach(target: &File) -> io::Result<()> {
    checked(unsafe { libc::umount2(descriptor(target).as_ptr(), libc::MNT_DETACH) })
}

fn mount_path(field: &[u8]) -> io::Result<String> {
    Ok(std::str::from_utf8(field)
        .map_err(Error::other)?
        .replace("\\040", " ")
        .replace("\\011", "\t")
        .replace("\\012", "\n")
        .replace("\\134", "\\"))
}

impl Linux {
    fn target(&self, path: &str) -> io::Result<(File, bool)> {
        let home = shisa_core::users::home(self.uid)
            .ok_or_else(|| Error::other(ShisaError::from_code(ErrorCode::NoHomeDirectory)))?;
        let path_ref = Path::new(path);
        let in_home = path_ref.starts_with(&home);
        let outside = || Error::other(ShisaError::from_code(ErrorCode::FolderOutsideAllowedRoot));
        if in_home && (home.parent() != Some(Path::new("/home")) || path_ref == home) {
            return Err(outside());
        }
        let mut parent = File::open("/")?;
        let mut prefix = std::path::PathBuf::from("/");
        let mut parent_mount = stat(&parent)?.stx_mnt_id;
        let mut boundary = None;
        for part in path[1..].split('/') {
            prefix.push(part);
            parent = open_directory(&parent, part)?;
            let info = stat(&parent)?;
            if in_home {
                if prefix == home {
                    supported(&parent)?;
                    if info.stx_uid != self.uid {
                        return Err(Error::other(ShisaError::from_code(
                            ErrorCode::FolderWrongOwner,
                        )));
                    }
                    boundary = Some(info.stx_mnt_id);
                }
                if let Some(mount_id) = boundary {
                    if info.stx_mnt_id != mount_id {
                        if prefix == path_ref {
                            return Ok((parent, true));
                        }
                        return Err(Error::other(ShisaError::from_code(
                            ErrorCode::FolderNestedMount,
                        )));
                    }
                    if info.stx_uid != self.uid {
                        return Err(Error::other(ShisaError::from_code(
                            ErrorCode::FolderWrongOwner,
                        )));
                    }
                }
            } else if let Some(mount_id) = boundary {
                if info.stx_mnt_id != mount_id {
                    if prefix == path_ref {
                        return Ok((parent, true));
                    }
                    return Err(Error::other(ShisaError::from_code(
                        ErrorCode::FolderNestedMount,
                    )));
                }
                if info.stx_uid != self.uid {
                    return Err(Error::other(ShisaError::from_code(
                        ErrorCode::FolderWrongOwner,
                    )));
                }
            } else if info.stx_mnt_id != parent_mount {
                if prefix == path_ref {
                    return Err(Error::other(ShisaError::from_code(
                        ErrorCode::FolderIsMountPoint,
                    )));
                }
                supported(&parent)?;
                if info.stx_uid != self.uid {
                    return Err(Error::other(ShisaError::from_code(
                        ErrorCode::FolderWrongOwner,
                    )));
                }
                boundary = Some(info.stx_mnt_id);
            }
            parent_mount = info.stx_mnt_id;
        }
        if boundary.is_none() {
            return Err(outside());
        }
        Ok((parent, false))
    }

    fn cover(&self, entry: &Entry) -> io::Result<File> {
        let path = Path::new(STORE).join(format!("cover-{}-{}", self.uid, entry.slot));
        match DirBuilder::new().mode(0o000).create(&path) {
            Ok(()) => File::open(STORE)?.sync_all()?,
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(path)?;
        let meta = file.metadata()?;
        if meta.uid() != 0 || meta.mode() & 0o777 != 0 {
            return Err(Error::other("invalid folder cover"));
        }
        Ok(file)
    }

    fn is_cover(&self, entry: &Entry, target: &File) -> io::Result<bool> {
        let source = self.cover(entry)?.metadata()?;
        let target = target.metadata()?;
        Ok(source.dev() == target.dev() && source.ino() == target.ino())
    }

    fn inspect(&self, entry: &Entry) -> io::Result<(File, bool)> {
        let (file, mounted) = self.target(&entry.path)?;
        if mounted {
            if !self.is_cover(entry, &file)? {
                return Err(Error::other(ShisaError::from_code(
                    ErrorCode::FolderUnrelatedMount,
                )));
            }
        } else if identity(&file)? != entry.id {
            return Err(Error::other(ShisaError::from_code(
                ErrorCode::FolderIdentityChanged,
            )));
        }
        Ok((file, mounted))
    }
}

impl Mounts for Linux {
    fn identify(&self, path: &str) -> io::Result<Identity> {
        let (file, mounted) = self.target(path)?;
        if mounted {
            return Err(Error::other(ShisaError::from_code(
                ErrorCode::FolderIsMountPoint,
            )));
        }
        identity(&file)
    }

    fn locked(&self, entry: &Entry) -> io::Result<bool> {
        self.inspect(entry).map(|(_, locked)| locked)
    }

    fn change(&self, entry: &Entry, lock: bool) -> io::Result<()> {
        let (target, locked) = self.inspect(entry)?;
        if lock == locked {
            return Ok(());
        }
        if lock {
            mount(&self.cover(entry)?, &target)?;
        } else {
            detach(&target)?;
        }
        if self.locked(entry)? != lock {
            return Err(Error::other("folder state could not be confirmed"));
        }
        Ok(())
    }

    fn release(&self, entry: &Entry) -> io::Result<()> {
        if let Ok((target, true)) = self.inspect(entry) {
            detach(&target)?;
        }
        let suffix = format!("/cover-{}-{}", self.uid, entry.slot);
        let mounts = std::fs::read("/proc/self/mountinfo")?;
        for line in mounts.split(|byte| *byte == b'\n') {
            let mut fields = line.split(|byte| *byte == b' ');
            let Some(id) = fields.next() else { continue };
            let Some(root) = fields.nth(2) else { continue };
            if !root.ends_with(suffix.as_bytes()) {
                continue;
            }
            let field = fields
                .next()
                .ok_or_else(|| Error::other("missing mount path"))?;
            let path = mount_path(field)?;
            let (target, mounted) = self.target(&path)?;
            if !mounted || stat(&target)?.stx_mnt_id.to_string().as_bytes() != id {
                return Err(Error::other("folder mount changed during release"));
            }
            if self.is_cover(entry, &target)? {
                detach(&target)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;

    #[test]
    fn mount_paths_decode_escaped_bytes_only_once() {
        assert_eq!(
            mount_path(br"/home/test/a\040b\011c\012d\134040").unwrap(),
            "/home/test/a b\tc\nd\\040"
        );
        assert!(mount_path(b"/home/test/\xff").is_err());
    }

    #[test]
    fn pinned_directory_survives_a_rename_and_rejects_symlink_substitution() {
        let root = std::env::temp_dir().join(format!("shisa-pinned-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let original = root.join("private");
        let renamed = root.join("renamed");
        fs::create_dir(&original).unwrap();
        let parent = File::open(&root).unwrap();
        let pinned = open_directory(&parent, "private").unwrap();
        let inode = pinned.metadata().unwrap().ino();
        fs::rename(&original, &renamed).unwrap();
        symlink(&renamed, &original).unwrap();
        for bad in ["private", ".", "..", "../renamed", "/"] {
            assert!(open_directory(&parent, bad).is_err());
        }
        fs::remove_file(&original).unwrap();
        fs::create_dir(&original).unwrap();
        let replacement = open_directory(&parent, "private").unwrap();
        assert_ne!(replacement.metadata().unwrap().ino(), inode);
        assert_eq!(pinned.metadata().unwrap().ino(), inode);
        assert_eq!(fs::metadata(&renamed).unwrap().ino(), inode);
        fs::remove_dir_all(root).unwrap();
    }
}
