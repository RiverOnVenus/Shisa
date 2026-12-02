//! User database lookups. shisad works with uids; the config files are named
//! after users, so both directions are needed.

use std::ffi::{CStr, CString, OsStr};
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::ptr;
use std::{io, mem};

const BUF_SIZE: usize = 16 * 1024;
const MAX_BUF_SIZE: usize = 1 << 20;

fn with_buffer<T>(mut read: impl FnMut(&mut [libc::c_char]) -> io::Result<T>) -> io::Result<T> {
    let mut buf = vec![0; BUF_SIZE];
    loop {
        match read(&mut buf) {
            Err(e) if e.raw_os_error() == Some(libc::ERANGE) && buf.len() < MAX_BUF_SIZE => {
                buf.resize(buf.len() * 2, 0);
            }
            result => return result,
        }
    }
}

enum Key<'a> {
    Name(&'a CStr),
    Uid(u32),
}

fn lookup(key: Key<'_>) -> io::Result<Option<(String, u32, PathBuf)>> {
    with_buffer(|buf| {
        let mut pwd: libc::passwd = unsafe { mem::zeroed() };
        let mut result = ptr::null_mut();
        let status = unsafe {
            match key {
                Key::Name(name) => libc::getpwnam_r(
                    name.as_ptr(),
                    &mut pwd,
                    buf.as_mut_ptr(),
                    buf.len(),
                    &mut result,
                ),
                Key::Uid(uid) => {
                    libc::getpwuid_r(uid, &mut pwd, buf.as_mut_ptr(), buf.len(), &mut result)
                }
            }
        };
        if status != 0 {
            return Err(io::Error::from_raw_os_error(status));
        }
        if result.is_null() {
            return Ok(None);
        }
        let name = unsafe { CStr::from_ptr(pwd.pw_name) }
            .to_string_lossy()
            .into_owned();
        let home = unsafe { CStr::from_ptr(pwd.pw_dir) };
        Ok(Some((
            name,
            pwd.pw_uid,
            PathBuf::from(OsStr::from_bytes(home.to_bytes())),
        )))
    })
}

/// Account name of a uid.
pub fn name(uid: u32) -> Option<String> {
    lookup(Key::Uid(uid))
        .ok()
        .flatten()
        .map(|(name, _, _)| name)
}

/// Home directory of a uid.
pub fn home(uid: u32) -> Option<PathBuf> {
    lookup(Key::Uid(uid))
        .ok()
        .flatten()
        .map(|(_, _, home)| home)
}

/// uid of an account name.
pub fn uid(name: &str) -> Option<u32> {
    lookup_uid(name).ok().flatten()
}

/// Resolve a policy filename, preserving NSS errors for reload diagnostics.
pub fn lookup_uid(name: &str) -> io::Result<Option<u32>> {
    let name = CString::new(name)?;
    Ok(lookup(Key::Name(&name))?.map(|(_, uid, _)| uid))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nss_buffer_retries_only_range_errors_up_to_the_limit() {
        let range = || io::Error::from_raw_os_error(libc::ERANGE);
        let size = with_buffer(|buf| {
            if buf.len() == BUF_SIZE {
                Err(range())
            } else {
                Ok(buf.len())
            }
        })
        .unwrap();
        assert_eq!(size, BUF_SIZE * 2);
        let mut last = 0;
        let err = with_buffer::<()>(|buf| {
            last = buf.len();
            Err(range())
        })
        .unwrap_err();
        assert_eq!(last, MAX_BUF_SIZE);
        assert_eq!(err.raw_os_error(), Some(libc::ERANGE));
        let err = with_buffer::<()>(|buf| {
            assert_eq!(buf.len(), BUF_SIZE);
            Err(io::Error::from_raw_os_error(libc::EIO))
        })
        .unwrap_err();
        assert_eq!(err.raw_os_error(), Some(libc::EIO));
    }

    #[test]
    fn own_account_round_trips() {
        let uid = unsafe { libc::getuid() };
        let name = name(uid).expect("own user");
        assert_eq!(uid_of_name(&name), Some(uid));
        assert!(home(uid).is_some_and(|h| h.is_absolute()));
    }

    fn uid_of_name(name: &str) -> Option<u32> {
        uid(name)
    }

    #[test]
    fn unknown_users() {
        assert_eq!(name(4_000_000_000), None);
        assert_eq!(lookup_uid("no-such-user-here").unwrap(), None);
        assert!(lookup_uid("invalid\0name").is_err());
    }
}
