use serde::{Deserialize, Serialize};
use serde_json::Value;
use shisa_core::commands::{self, Tool};
use shisa_core::files::{WriteDurability, read_small_file, write_atomic};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;
use tracing::{debug, warn};
use zbus::blocking::proxy::Builder;
use zbus::blocking::{Connection, Proxy};
use zbus::names::BusName;
use zbus::proxy::CacheProperties;

const POLL: Duration = Duration::from_millis(500);
const MONITOR_SELF_HEAL_POLL: Duration = Duration::from_secs(5);
const MAX_SNAPSHOT_BYTES: u64 = 1024 * 1024;
const MAX_OUTPUT: u64 = 8 * 1024 * 1024;

mod pipewire_monitor;

#[derive(Clone, Default)]
struct Desired {
    read: u64,
    locked: HashSet<String>,
    protected: HashSet<String>,
    version: (u64, u64),
    windows: HashMap<u32, (u64, String)>,
    graph: Option<Arc<pipewire_monitor::Graph>>,
    graph_revision: u64,
}

type SharedMediaState = Arc<(Mutex<Desired>, Condvar)>;

/// Instance-owned playback muting controller without process-global statics.
pub(crate) struct MediaRuntime {
    state: SharedMediaState,
}

impl MediaRuntime {
    pub(crate) fn start() -> Option<Self> {
        let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from)?;
        if let Err(error) = fs::create_dir_all(runtime.join("shisa")) {
            warn!("media snapshots: {error}");
            return None;
        }
        let state: SharedMediaState = Arc::new((Mutex::new(Desired::default()), Condvar::new()));
        {
            let state = Arc::clone(&state);
            if let Err(error) = std::thread::Builder::new()
                .name("media".into())
                .spawn(move || run(&runtime, &state))
            {
                warn!("media worker: {error}");
            }
        }
        {
            let state = Arc::clone(&state);
            if let Err(error) = std::thread::Builder::new()
                .name("pipewire".into())
                .spawn(move || pipewire_monitor::watch(&state))
            {
                warn!("PipeWire monitor: {error}");
            }
        }
        if std::env::var("SHISA_PAUSE_MEDIA").as_deref() == Ok("1") {
            let state = Arc::clone(&state);
            if let Err(error) = std::thread::Builder::new()
                .name("mpris".into())
                .spawn(move || watch_players(&state))
            {
                warn!("MPRIS worker: {error}");
            }
        }
        Some(Self { state })
    }

    pub(crate) fn publish(&self, read: u64, protected: &[String], allowed: &[String]) {
        let mut state = self.state.0.lock().unwrap();
        if read <= state.read {
            return;
        }
        state.read = read;
        state.protected = protected.iter().cloned().collect();
        state.locked = protected
            .iter()
            .filter(|app| !allowed.contains(app))
            .cloned()
            .collect();
        self.state.1.notify_all();
    }

    pub(crate) fn publish_windows(&self, version: (u64, u64), windows: Vec<(u32, String)>) -> bool {
        let mut windows: HashMap<_, _> = windows
            .into_iter()
            .filter_map(|(pid, app)| Some((pid, (Process::read(pid)?.started, app))))
            .collect();
        let mut state = self.state.0.lock().unwrap();
        if version <= state.version {
            return false;
        }
        for (pid, (started, app)) in &state.windows {
            if !windows.contains_key(pid)
                && state.protected.contains(app)
                && Process::read(*pid).is_some_and(|process| process.started == *started)
            {
                windows.insert(*pid, (*started, app.clone()));
            }
        }
        state.version = version;
        state.windows = windows;
        self.state.1.notify_all();
        true
    }
}

struct Process {
    parent: u32,
    started: u64,
    cgroup: String,
}

impl Process {
    fn read(pid: u32) -> Option<Self> {
        let path = PathBuf::from(format!("/proc/{pid}"));
        // SAFETY: `geteuid` takes no arguments and has no safety preconditions.
        if fs::metadata(&path).ok()?.uid() != unsafe { libc::geteuid() } {
            return None;
        }
        let stat = fs::read_to_string(path.join("stat")).ok()?;
        let (_, fields) = stat.rsplit_once(") ")?;
        let mut fields = fields.split_ascii_whitespace().skip(1);
        let parent = fields.next()?.parse().ok()?;
        let started = fields.nth(17)?.parse().ok()?;
        let cgroup = fs::read_to_string(path.join("cgroup"))
            .unwrap_or_default()
            .lines()
            .find_map(|line| line.strip_prefix("0::"))
            .unwrap_or_default()
            .to_owned();
        Some(Self {
            parent,
            started,
            cgroup,
        })
    }
}

fn unit_app(cgroup: &str) -> Option<String> {
    let unit = cgroup
        .split('/')
        .rev()
        .find_map(|part| part.strip_prefix("app-"))?;
    let escaped = if let Some(scope) = unit.strip_suffix(".scope") {
        let (name, instance) = scope
            .strip_prefix("flatpak-")
            .unwrap_or(scope)
            .rsplit_once('-')?;
        if name.contains('-') || instance.is_empty() {
            return None;
        }
        name
    } else {
        let service = unit.strip_suffix(".service")?;
        service.split_once('@').map_or(service, |(name, _)| name)
    };
    let mut bytes = Vec::with_capacity(escaped.len());
    let mut remaining = escaped.as_bytes();
    while let Some((&first, rest)) = remaining.split_first() {
        if first == b'\\' {
            let hex = std::str::from_utf8(rest.strip_prefix(b"x")?.get(..2)?).ok()?;
            bytes.push(u8::from_str_radix(hex, 16).ok()?);
            remaining = &rest[3..];
        } else {
            bytes.push(first);
            remaining = rest;
        }
    }
    String::from_utf8(bytes).ok()
}

fn owner(desired: &Desired, process: &impl Fn(u32) -> Option<Process>, pid: u32) -> Option<String> {
    let mut candidate = pid;
    let mut child_started = u64::MAX;
    for depth in 0..32 {
        let identity = process(candidate)?;
        if identity.started > child_started {
            return None;
        }
        if let Some((started, app)) = desired.windows.get(&candidate)
            && *started == identity.started
        {
            return desired.protected.contains(app).then(|| app.clone());
        }
        if depth == 0
            && let Some(app) = unit_app(&identity.cgroup)
        {
            return desired.protected.contains(&app).then_some(app);
        }
        child_started = identity.started;
        candidate = identity.parent;
        if candidate <= 1 {
            return None;
        }
    }
    None
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Deserialize, Serialize)]
enum Server {
    PipeWire(u64),
    Pulse(u64),
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Deserialize, Serialize)]
struct StreamId {
    server: Server,
    index: u32,
    serial: u64,
    pid: u32,
    started: u64,
}

struct Stream {
    id: StreamId,
    muted: bool,
    soft_muted: Option<bool>,
    volume: Value,
}

#[derive(Clone, Deserialize, Serialize)]
struct Saved {
    id: StreamId,
    app: String,
    mute: bool,
}

struct Inventory {
    server: Server,
    streams: Vec<Stream>,
    live: HashSet<(u32, u64)>,
}

fn bounded_command(
    program: &Path,
    args: &[&str],
    env: impl IntoIterator<Item = (&'static str, PathBuf)>,
) -> Option<Vec<u8>> {
    let timeout = commands::resolve(Tool::Timeout)?;
    let mut child = Command::new(timeout)
        .args(["--kill-after=0.1", "0.5"])
        .arg(program)
        .args(args)
        .env("LC_ALL", "C")
        .envs(env)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .ok()?;
    let mut data = Vec::new();
    let read = child
        .stdout
        .take()?
        .take(MAX_OUTPUT + 1)
        .read_to_end(&mut data);
    let status = child.wait().ok()?;
    (status.success() && read.ok()? as u64 <= MAX_OUTPUT).then_some(data)
}

fn command(tool: Tool, args: &[&str]) -> Option<Vec<u8>> {
    let program = commands::resolve(tool)?;
    bounded_command(&program, args, [])
}

fn number(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| value.as_str()?.parse().ok())
}

fn pid(value: &Value) -> Option<u32> {
    let pid = u32::try_from(number(value)?).ok()?;
    (pid > 0).then_some(pid)
}

fn pipewire_server(core: &Value) -> Option<Server> {
    let cookie = &core["info"]["cookie"];
    Some(Server::PipeWire(number(cookie).or_else(|| {
        Some(u64::from(i32::try_from(cookie.as_i64()?).ok()? as u32))
    })?))
}

fn pipewire<'a>(
    dump: impl Iterator<Item = &'a Value> + Clone,
    process: &impl Fn(u32) -> Option<Process>,
) -> Option<Inventory> {
    let server = pipewire_server(
        dump.clone()
            .find(|item| item["type"] == "PipeWire:Interface:Core")?,
    )?;
    let clients: HashMap<_, _> = dump
        .clone()
        .filter(|item| item["type"] == "PipeWire:Interface:Client")
        .filter_map(|item| {
            let props = &item["info"]["props"];
            let client_pid = pid(&props["application.process.id"])
                .or_else(|| pid(&props["pipewire.sec.pid"]))?;
            Some((number(&item["id"])?, client_pid))
        })
        .collect();
    let playback = dump.filter_map(|item| {
        let props = &item["info"]["props"];
        if item["type"] != "PipeWire:Interface:Node"
            || props["media.class"] != "Stream/Output/Audio"
        {
            return None;
        }
        let index = u32::try_from(number(&item["id"])?).ok()?;
        let serial = number(&props["object.serial"])?;
        Some(((index, serial), item))
    });
    let live = playback.clone().map(|(id, _)| id).collect();
    let streams = playback
        .filter_map(|((index, serial), item)| {
            let props = &item["info"]["props"];
            let stream_pid = pid(&props["application.process.id"])
                .or_else(|| clients.get(&number(&props["client.id"])?).copied())?;
            let params = item["info"]["params"]["Props"].as_array()?;
            let audio = params.iter().find(|param| param["softMute"].is_boolean())?;
            Some(Stream {
                id: StreamId {
                    server,
                    index,
                    serial,
                    pid: stream_pid,
                    started: process(stream_pid)?.started,
                },
                muted: audio["mute"].as_bool()?,
                soft_muted: Some(audio["softMute"].as_bool()?),
                volume: audio["channelVolumes"].clone(),
            })
        })
        .collect();
    Some(Inventory {
        server,
        streams,
        live,
    })
}

fn pulse_command(runtime: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let socket = runtime.join("pulse/native");
    let address = format!("--server=unix:{}", socket.to_str()?);
    let mut command_args = vec![address.as_str(), "--format=json"];
    command_args.extend_from_slice(args);
    let pactl = commands::resolve(Tool::Pactl)?;
    bounded_command(
        &pactl,
        &command_args,
        [
            ("PULSE_COOKIE", runtime.join("shisa/pulse-cookie")),
            ("PULSE_CLIENTCONFIG", PathBuf::from("/dev/null")),
            ("PULSE_SERVER", PathBuf::from(address.as_str())),
        ],
    )
}

fn pulse_server(runtime: &Path) -> Option<Server> {
    let info: Value = serde_json::from_slice(&pulse_command(runtime, &["info"])?).ok()?;
    if info["server_name"] != "pulseaudio" {
        return None;
    }
    let (upper, lower) = info["cookie"].as_str()?.split_once(':')?;
    let upper = u16::from_str_radix(upper, 16).ok()?;
    let lower = u16::from_str_radix(lower, 16).ok()?;
    Some(Server::Pulse((u64::from(upper) << 16) | u64::from(lower)))
}

fn pulse_streams(
    server: Server,
    entries: &[Value],
    process: &impl Fn(u32) -> Option<Process>,
) -> Inventory {
    let playback = entries.iter().filter_map(|entry| {
        let index = u32::try_from(number(&entry["index"])?).ok()?;
        Some(((index, number(&entry["client"])?), entry))
    });
    let live = playback.clone().map(|(id, _)| id).collect();
    let streams = playback
        .filter_map(|((index, serial), entry)| {
            let stream_pid = pid(&entry["properties"]["application.process.id"])?;
            Some(Stream {
                id: StreamId {
                    server,
                    index,
                    serial,
                    pid: stream_pid,
                    started: process(stream_pid)?.started,
                },
                muted: entry["mute"].as_bool()?,
                soft_muted: None,
                volume: Value::Null,
            })
        })
        .collect();
    Inventory {
        server,
        streams,
        live,
    }
}

fn pulse(
    runtime: &Path,
    process: &impl Fn(u32) -> Option<Process>,
    skipped: &mut bool,
) -> Option<Inventory> {
    let socket = runtime.join("pulse/native");
    if !socket.exists() {
        return None;
    }
    let server = pulse_server(runtime)?;
    let read = |args: &[&str]| -> Option<Value> {
        serde_json::from_slice(&pulse_command(runtime, args)?).ok()
    };
    if !pulse_can_mute(runtime)? {
        if !*skipped {
            debug!("audio hiding skipped: PulseAudio would save the mute state");
            *skipped = true;
        }
        return None;
    }
    let entries = read(&["list", "sink-inputs"])?;
    Some(pulse_streams(server, entries.as_array()?, process))
}

fn pulse_can_mute(runtime: &Path) -> Option<bool> {
    let modules: Vec<Value> =
        serde_json::from_slice(&pulse_command(runtime, &["list", "modules"])?).ok()?;
    Some(
        !modules
            .iter()
            .any(|module| module["name"] == "module-stream-restore"),
    )
}

fn set_mute(runtime: &Path, stream: &Stream, mute: bool, restoring: bool) -> bool {
    let index = stream.id.index.to_string();
    match stream.id.server {
        Server::PipeWire(_) => {
            let set = |param: &str| {
                command(Tool::PwCli, &["set-param", &index, "Props", param]).is_some()
            };
            set(&format!("{{ softMute: {mute} }}"))
                && (!restoring || mute || set(&format!("{{ mute: {} }}", stream.muted)))
        }
        Server::Pulse(_) => {
            pulse_server(runtime) == Some(stream.id.server)
                && pulse_can_mute(runtime) == Some(true)
                && pulse_command(
                    runtime,
                    &["set-sink-input-mute", &index, if mute { "1" } else { "0" }],
                )
                .is_some()
        }
    }
}

#[derive(Default)]
struct Snapshots {
    saved: HashMap<StreamId, Saved>,
    applied: HashMap<StreamId, (bool, Value)>,
}

impl Snapshots {
    fn load(path: &Path) -> Self {
        let Some(entries) = read_small_file(path, MAX_SNAPSHOT_BYTES, |_, _| Ok(()))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Vec<Saved>>(&bytes).ok())
        else {
            return Self::default();
        };
        Self {
            saved: entries.into_iter().map(|entry| (entry.id, entry)).collect(),
            applied: HashMap::new(),
        }
    }

    fn reconcile(
        &mut self,
        desired: &Desired,
        inventory: Inventory,
        owner: impl Fn(u32) -> Option<String>,
        store: impl Fn(&HashMap<StreamId, Saved>) -> bool,
        set: impl Fn(&Stream, bool, bool) -> bool,
    ) {
        let changed = self.saved.len();
        self.saved.retain(|id, _| {
            std::mem::discriminant(&id.server) != std::mem::discriminant(&inventory.server)
                || (id.server == inventory.server
                    && inventory.live.contains(&(id.index, id.serial)))
        });
        self.applied.retain(|id, _| self.saved.contains_key(id));
        if changed != self.saved.len() {
            store(&self.saved);
        }
        for stream in &inventory.streams {
            let app = owner(stream.id.pid).filter(|app| desired.locked.contains(app));
            if let Some(entry) = self.saved.get(&stream.id) {
                if desired.version.0 == 0 && desired.locked.contains(&entry.app) {
                    continue;
                }
                if app.as_deref() != Some(entry.app.as_str()) {
                    if (stream.soft_muted.is_none() && stream.muted == entry.mute)
                        || set(stream, entry.mute, true)
                    {
                        self.saved.remove(&stream.id);
                        self.applied.remove(&stream.id);
                        store(&self.saved);
                    }
                    continue;
                }
            }
            if let std::collections::hash_map::Entry::Vacant(entry) = self.saved.entry(stream.id) {
                let Some(app) = app else {
                    continue;
                };
                let mute = stream.soft_muted.unwrap_or(stream.muted);
                entry.insert(Saved {
                    id: stream.id,
                    app,
                    mute,
                });
                if !store(&self.saved) {
                    self.saved.remove(&stream.id);
                    continue;
                }
            }
            let observed = (stream.muted, stream.volume.clone());
            let needs_mute = match stream.soft_muted {
                Some(soft) => !soft || self.applied.get(&stream.id) != Some(&observed),
                None => !stream.muted,
            };
            if needs_mute && set(stream, true, false) {
                self.applied.insert(stream.id, observed);
            }
        }
    }
}

fn pause_players(connection: &Connection, locked: &impl Fn(u32) -> bool) -> zbus::Result<()> {
    let bus = zbus::blocking::fdo::DBusProxy::new(connection)?;
    let mut visited = HashSet::new();
    for name in bus.list_names()? {
        if !name.as_str().starts_with("org.mpris.MediaPlayer2.") {
            continue;
        }
        let Ok(owner) = bus.get_name_owner(name.inner().clone()) else {
            continue;
        };
        if !visited.insert(owner.clone()) {
            continue;
        }
        let Ok(pid) = bus.get_connection_unix_process_id(BusName::from(owner.clone())) else {
            continue;
        };
        if !locked(pid) {
            continue;
        }
        let Ok(player) = Builder::<Proxy<'_>>::new(connection)
            .destination(owner)?
            .path("/org/mpris/MediaPlayer2")?
            .interface("org.mpris.MediaPlayer2.Player")?
            .cache_properties(CacheProperties::No)
            .build()
        else {
            continue;
        };
        if player
            .get_property::<String>("PlaybackStatus")
            .is_ok_and(|status| status == "Playing")
            && player.get_property::<bool>("CanPause").unwrap_or(false)
            && locked(pid)
        {
            let _: zbus::Result<()> = player.call("Pause", &());
        }
    }
    Ok(())
}

fn run(runtime: &Path, shared: &SharedMediaState) {
    let path = runtime.join("shisa/media-snapshots.json");
    let mut snapshots = Snapshots::load(&path);
    let mut skipped_pulse = false;
    let store = |saved: &HashMap<StreamId, Saved>| {
        serde_json::to_vec(&saved.values().collect::<Vec<_>>()).is_ok_and(|bytes| {
            bytes.len() as u64 <= MAX_SNAPSHOT_BYTES
                && write_atomic(
                    &path,
                    &path.with_extension("tmp"),
                    &bytes,
                    WriteDurability::RenameOnly,
                )
                .is_ok()
        })
    };
    let mut state = shared.0.lock().unwrap();
    loop {
        if state.read == 0
            || (snapshots.saved.is_empty() && (state.locked.is_empty() || state.version.0 == 0))
        {
            state = shared.1.wait(state).unwrap();
            continue;
        }
        let desired = state.clone();
        drop(state);
        let process = Process::read;
        let owner = |pid| {
            (desired.version.0 != 0)
                .then(|| owner(&desired, &process, pid))
                .flatten()
        };
        let inventory = desired
            .graph
            .as_ref()
            .and_then(|graph| pipewire(graph.values(), &process))
            .or_else(|| {
                let dump =
                    serde_json::from_slice::<Vec<Value>>(&command(Tool::PwDump, &[])?).ok()?;
                pipewire(dump.iter(), &process)
            })
            .or_else(|| pulse(runtime, &process, &mut skipped_pulse));
        if let Some(inventory) = inventory {
            snapshots.reconcile(
                &desired,
                inventory,
                owner,
                store,
                |stream, mute, restoring| {
                    current_stream(shared, &desired, stream.id)
                        && Process::read(stream.id.pid)
                            .is_some_and(|proc| proc.started == stream.id.started)
                        && set_mute(runtime, stream, mute, restoring)
                },
            );
        }
        state = shared.0.lock().unwrap();
        let wait = if state.graph.is_some() {
            MONITOR_SELF_HEAL_POLL
        } else {
            POLL
        };
        state = shared
            .1
            .wait_timeout_while(state, wait, |state| {
                same_policy(state, &desired) && state.graph_revision == desired.graph_revision
            })
            .unwrap()
            .0;
    }
}

fn same_policy(state: &Desired, desired: &Desired) -> bool {
    state.read == desired.read && state.version == desired.version
}

fn current_stream(shared: &SharedMediaState, desired: &Desired, id: StreamId) -> bool {
    let state = shared.0.lock().unwrap();
    same_policy(&state, desired)
        && match id.server {
            Server::PipeWire(_) => state
                .graph
                .as_ref()
                .map_or(desired.graph.is_none(), |graph| graph.contains_stream(id)),
            Server::Pulse(_) => state.graph.is_none(),
        }
}

fn watch_players(shared: &SharedMediaState) {
    let mut connection = None;
    let mut state = shared.0.lock().unwrap();
    loop {
        if state.locked.is_empty() || state.version.0 == 0 {
            state = shared.1.wait(state).unwrap();
            continue;
        }
        let desired = state.clone();
        drop(state);
        if connection.as_ref().is_none_or(Connection::is_closed) {
            connection = zbus::blocking::connection::Builder::session()
                .and_then(|builder| builder.method_timeout(Duration::from_millis(300)).build())
                .ok();
        }
        if let Some(connection) = &connection {
            let _ = pause_players(connection, &|pid| {
                same_policy(&shared.0.lock().unwrap(), &desired)
                    && owner(&desired, &Process::read, pid)
                        .is_some_and(|app| desired.locked.contains(&app))
            });
        }
        state = shared.0.lock().unwrap();
        state = shared
            .1
            .wait_timeout_while(state, Duration::from_secs(1), |state| {
                same_policy(state, &desired)
            })
            .unwrap()
            .0;
    }
}

#[cfg(test)]
mod tests;
