mod linux;
mod registry;

use linux::Linux;
use registry::Registry;
use shisa_core::dbus::FolderStatus;
use shisa_core::error::{ErrorCode, ShisaError};
use shisad::folders::{MAX_PATH, SOCKET, STORE, TIMEOUT};
use shisad::notify::Notify;
use std::fs;
use std::io::{self, BufRead, BufReader, Error, ErrorKind, Read, Write};
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;

fn execute(uid: u32, action: &str, path: &str) -> io::Result<Vec<FolderStatus>> {
    if uid == 0 {
        return Err(Error::other(ShisaError::new(
            ErrorCode::FolderInvalidPath,
            "root folders are unsupported",
        )));
    }
    let file = Path::new(STORE).join(uid.to_string());
    Registry::load(&file)?.apply(&Linux { uid }, action, path)
}

fn serve(mut socket: UnixStream) -> io::Result<()> {
    socket.set_read_timeout(Some(TIMEOUT))?;
    socket.set_write_timeout(Some(TIMEOUT))?;
    let mut line = String::new();
    BufReader::new((&socket).take((MAX_PATH + 64) as u64)).read_line(&mut line)?;
    let Some(line) = line.strip_suffix('\n') else {
        return Ok(());
    };
    let mut fields = line.splitn(3, '\t');
    let (Some(uid), Some(action), Some(path)) = (
        fields.next().and_then(|uid| uid.parse().ok()),
        fields.next(),
        fields.next(),
    ) else {
        return Ok(());
    };
    match execute(uid, action, path) {
        Ok(rows) => {
            for row in rows {
                writeln!(socket, "{}\t{}", row.state, row.path)?;
            }
            writeln!(socket, "ok")
        }
        Err(error) => {
            let (code, detail) =
                if let Some(shisa) = error.get_ref().and_then(|e| e.downcast_ref::<ShisaError>()) {
                    (
                        shisa.code.wire_code(),
                        shisa.detail.replace(['\r', '\n'], " "),
                    )
                } else {
                    (
                        ErrorCode::IoFailed.wire_code(),
                        error.to_string().replace(['\r', '\n'], " "),
                    )
                };
            writeln!(socket, "error\t{code}\t{detail}")
        }
    }
}

fn main() -> io::Result<()> {
    if unsafe { libc::geteuid() } != 0 {
        return Err(Error::other("requires the system service"));
    }
    for path in [Path::new(STORE), Path::new(SOCKET).parent().unwrap()] {
        let meta = fs::symlink_metadata(path)?;
        if !meta.is_dir() || meta.uid() != 0 || meta.mode() & 0o077 != 0 {
            return Err(Error::other("unsafe folder service directory"));
        }
    }
    match fs::remove_file(SOCKET) {
        Err(error) if error.kind() != ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    let release = std::env::args().nth(1).as_deref() == Some("--release");
    if release && std::env::var("SERVICE_RESULT").as_deref() != Ok("success") {
        return Ok(());
    }
    let action = if release { "release-all" } else { "lock-all" };
    let mut failed = false;
    for entry in fs::read_dir(STORE)? {
        if let Ok(uid) = entry?.file_name().to_string_lossy().parse::<u32>()
            && let Err(error) = execute(uid, action, "")
        {
            eprintln!("folder {action} failed for uid {uid}: {error}");
            failed = true;
        }
    }
    if release {
        return if failed {
            Err(Error::other("some folder mounts remain"))
        } else {
            Ok(())
        };
    }
    let listener = UnixListener::bind(SOCKET)?;
    if let Some(notify) = Notify::connect() {
        notify.ready();
    }
    for connection in listener.incoming() {
        if let Err(error) = serve(connection?) {
            eprintln!("folder request failed: {error}");
        }
    }
    Ok(())
}
