use shisa_core::dbus::FolderStatus;
use shisa_core::error::{ErrorCode, ShisaError, ShisaResult};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

pub const SOCKET: &str = "/run/shisa-folders/control";
pub const STORE: &str = "/var/lib/shisa-folders";
pub const LIMIT: usize = 64;
pub const MAX_PATH: usize = 4095;
pub const TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Debug)]
pub struct Client {
    store: PathBuf,
    socket: PathBuf,
}

impl Client {
    pub fn new(store: PathBuf, socket: PathBuf) -> Self {
        Self { store, socket }
    }

    pub fn system() -> Self {
        Self::new(PathBuf::from(STORE), PathBuf::from(SOCKET))
    }

    pub fn registered(&self, uid: u32) -> io::Result<bool> {
        self.store.join(uid.to_string()).try_exists()
    }

    pub fn request(&self, uid: u32, action: &str, path: &str) -> ShisaResult<Vec<FolderStatus>> {
        if matches!(action, "list" | "lock-all") && matches!(self.registered(uid), Ok(false)) {
            return Ok(Vec::new());
        }
        self.exchange(uid, action, path).map_err(|error| {
            ShisaError::new(
                ErrorCode::FolderServiceUnavailable,
                format!("folder service: {error}"),
            )
        })?
    }

    fn exchange(
        &self,
        uid: u32,
        action: &str,
        path: &str,
    ) -> io::Result<ShisaResult<Vec<FolderStatus>>> {
        let mut socket = UnixStream::connect(&self.socket)?;
        socket.set_read_timeout(Some(TIMEOUT))?;
        socket.set_write_timeout(Some(TIMEOUT))?;
        writeln!(socket, "{uid}\t{action}\t{path}")?;
        let mut rows = Vec::new();
        for line in BufReader::new(socket.take(((LIMIT + 1) * (MAX_PATH + 64)) as u64)).lines() {
            let line = line?;
            if line == "ok" {
                return Ok(Ok(rows));
            }
            if let Some(rest) = line.strip_prefix("error\t") {
                let err = match rest.split_once('\t') {
                    Some((code, detail)) => {
                        let code = ErrorCode::from_wire_code(code).unwrap_or(ErrorCode::IoFailed);
                        ShisaError::new(code, detail)
                    }
                    None => ShisaError::new(ErrorCode::IoFailed, rest),
                };
                return Ok(Err(err));
            }
            let Some((status, path)) = line.split_once('\t') else {
                break;
            };
            if !valid_path(path) || !matches!(status, "locked" | "unlocked" | "unavailable") {
                break;
            }
            rows.push(FolderStatus {
                path: path.to_owned(),
                state: status.to_owned(),
            });
        }
        Err(io::Error::other("incomplete folder service response"))
    }
}

pub fn valid_path(path: &str) -> bool {
    path.len() <= MAX_PATH
        && path.starts_with('/')
        && !path.chars().any(char::is_control)
        && path[1..]
            .split('/')
            .all(|part| !matches!(part, "" | "." | ".."))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixListener;

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("shisad-folders-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn unregistered_client_skips_the_helper_socket() {
        let dir = scratch("unregistered");
        let client = Client::new(dir.join("store"), dir.join("missing.sock"));
        assert!(!client.registered(1000).unwrap());
        assert!(client.request(1000, "list", "").unwrap().is_empty());
        assert!(client.request(1000, "lock-all", "").unwrap().is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn unreadable_store_fails_closed_instead_of_skipping_lock() {
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let dir = scratch("unreadable");
        let store = dir.join("store");
        fs::create_dir(&store).unwrap();
        fs::set_permissions(&store, fs::Permissions::from_mode(0o000)).unwrap();
        let client = Client::new(store.clone(), dir.join("missing.sock"));
        assert_eq!(
            client.registered(1000).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        let error = client.request(1000, "lock-all", "").unwrap_err();
        assert_eq!(error.code, ErrorCode::FolderServiceUnavailable);
        assert!(error.detail.starts_with("folder service:"), "{error}");
        fs::set_permissions(&store, fs::Permissions::from_mode(0o700)).unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn registered_client_sends_requests_over_its_configured_socket() {
        let dir = scratch("registered");
        let store = dir.join("store");
        let socket = dir.join("control");
        fs::create_dir(&store).unwrap();
        fs::write(store.join("1000"), "").unwrap();
        let listener = UnixListener::bind(&socket).unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(&stream).read_line(&mut line).unwrap();
            assert_eq!(line, "1000\tlist\t\n");
            writeln!(stream, "locked\t/home/tester/Private").unwrap();
            writeln!(stream, "ok").unwrap();
        });
        let client = Client::new(store, socket);
        assert!(client.registered(1000).unwrap());
        assert_eq!(
            client.request(1000, "list", "").unwrap(),
            vec![FolderStatus {
                path: "/home/tester/Private".to_string(),
                state: "locked".to_string(),
            }]
        );
        server.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }
}
