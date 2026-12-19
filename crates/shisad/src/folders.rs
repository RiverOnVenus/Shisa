use shisa_core::dbus::FolderRow;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

pub const SOCKET: &str = "/run/shisa-folders/control";
pub const STORE: &str = "/var/lib/shisa-folders";
pub const LIMIT: usize = 64;
pub const MAX_PATH: usize = 4095;
pub const TIMEOUT: Duration = Duration::from_secs(5);

pub fn valid_path(path: &str) -> bool {
    path.len() <= MAX_PATH
        && path.starts_with('/')
        && !path.chars().any(char::is_control)
        && path[1..]
            .split('/')
            .all(|part| !matches!(part, "" | "." | ".."))
}

pub fn registered(uid: u32) -> io::Result<bool> {
    Path::new(STORE).join(uid.to_string()).try_exists()
}

pub fn request(uid: u32, action: &str, path: &str) -> Result<Vec<FolderRow>, String> {
    if matches!(action, "list" | "lock-all") && matches!(registered(uid), Ok(false)) {
        return Ok(Vec::new());
    }
    exchange(uid, action, path).map_err(|error| format!("folder service: {error}"))?
}

fn exchange(uid: u32, action: &str, path: &str) -> io::Result<Result<Vec<FolderRow>, String>> {
    let mut socket = UnixStream::connect(SOCKET)?;
    socket.set_read_timeout(Some(TIMEOUT))?;
    socket.set_write_timeout(Some(TIMEOUT))?;
    writeln!(socket, "{uid}\t{action}\t{path}")?;
    let mut rows = Vec::new();
    for line in BufReader::new(socket.take(((LIMIT + 1) * (MAX_PATH + 64)) as u64)).lines() {
        let line = line?;
        if line == "ok" {
            return Ok(Ok(rows));
        }
        if let Some(message) = line.strip_prefix("error\t") {
            return Ok(Err(message.into()));
        }
        let Some((status, path)) = line.split_once('\t') else {
            break;
        };
        if !valid_path(path) || !matches!(status, "locked" | "unlocked" | "unavailable") {
            break;
        }
        rows.push((path.to_owned(), status.to_owned()));
    }
    Err(io::Error::other("incomplete folder service response"))
}
