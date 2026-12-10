use super::*;
use serde_json::json;
use std::cell::RefCell;
use std::io::{BufRead, BufReader};
use std::process::Child;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

fn process(parent: u32, started: u64, cgroup: &str) -> Process {
    Process {
        parent,
        started,
        cgroup: cgroup.into(),
    }
}

#[test]
fn process_ownership_uses_live_window_pids_and_dedicated_app_units() {
    let desired = Desired {
        protected: HashSet::from(["chat-app".into(), "player".into()]),
        windows: HashMap::from([(10, (100, "chat-app".into())), (20, (200, "player".into()))]),
        ..Desired::default()
    };
    let processes = |pid| match pid {
        10 => Some(process(1, 100, "/session-1.scope")),
        11 => Some(process(10, 110, "/session-1.scope")),
        12 => Some(process(1, 120, "/session-1.scope")),
        13 => Some(process(
            1,
            130,
            r"/app.slice/app-flatpak-chat\x2dapp-765.scope/helper",
        )),
        14 => Some(process(1, 140, "/app.slice/app-chat-app-other-765.scope")),
        15 => Some(process(1, 150, "/app.slice/app-player@autostart.service")),
        20 => Some(process(1, 201, "/session-1.scope")),
        _ => None,
    };
    assert_eq!(owner(&desired, &processes, 10).as_deref(), Some("chat-app"));
    assert_eq!(owner(&desired, &processes, 11).as_deref(), Some("chat-app"));
    assert_eq!(owner(&desired, &processes, 12), None);
    assert_eq!(owner(&desired, &processes, 13).as_deref(), Some("chat-app"));
    assert_eq!(owner(&desired, &processes, 14), None);
    assert_eq!(owner(&desired, &processes, 15).as_deref(), Some("player"));
    assert_eq!(owner(&desired, &processes, 20), None);
}

#[test]
fn pipewire_only_accepts_playback_and_knows_native_and_compatibility_client_pids() {
    let native = json!({
        "id": 21, "type": "PipeWire:Interface:Node", "info": {
            "props": {"media.class": "Stream/Output/Audio", "object.serial": 81, "client.id": 9},
            "params": {"Props": [{"mute": false, "softMute": false}]}
        }
    });
    let mut compat = native.clone();
    compat["id"] = json!(22);
    compat["info"]["props"]["application.process.id"] = json!("120");
    compat["info"]["props"]["object.serial"] = json!(82);
    let mut capture = native.clone();
    capture["info"]["props"]["media.class"] = json!("Stream/Input/Audio");
    let mut sink = native.clone();
    sink["info"]["props"]["media.class"] = json!("Audio/Sink");
    let dump = [
        json!({"id": 0, "type": "PipeWire:Interface:Core", "info": {"cookie": -1}}),
        json!({
            "id": 9, "type": "PipeWire:Interface:Client", "info": {
                "props": {"pipewire.sec.pid": 110}
            }
        }),
        native,
        compat,
        capture,
        sink,
    ];
    let result = pipewire(dump.iter(), &|_| Some(process(1, 99, ""))).unwrap();
    assert_eq!(result.server, Server::PipeWire(u32::MAX.into()));
    let pids: Vec<_> = result.streams.iter().map(|stream| stream.id.pid).collect();
    assert_eq!(pids, [110, 120]);
}

#[test]
fn pipewire_monitor_merges_updates_and_invalidates_a_reused_node() {
    let mut output = concat!(
        r#"[{"id":0,"type":"PipeWire:Interface:Core","info":{"cookie":15}},"#,
        r#"{"id":4,"type":"PipeWire:Interface:Client","info":{"props":{"pipewire.sec.pid":20}}}]"#,
        "\n",
        r#"[{"id":30,"type":"PipeWire:Interface:Node","info":{"props":{"media.class":"Stream/Output/Audio","object.serial":50,"client.id":4},"params":{"Props":[{"mute":false,"softMute":false}]}}}]"#,
        "\n",
        r#"[{"id":30,"info":null}]"#,
        "\n",
        r#"[{"id":30,"type":"PipeWire:Interface:Node","info":{"props":{"media.class":"Stream/Output/Audio","object.serial":51,"client.id":4},"params":{"Props":[{"mute":false,"softMute":false}]}}}]"#,
        "\n"
    ).as_bytes();
    let mut graph = pipewire_monitor::Graph::default();
    let process = |_| Some(process(1, 99, ""));
    assert!(graph.update(pipewire_monitor::read_changes(&mut output).unwrap()));
    assert!(graph.update(pipewire_monitor::read_changes(&mut output).unwrap()));
    let before = pipewire(graph.values(), &process).unwrap().streams[0].id;
    assert!(graph.contains_stream(before));
    assert!(graph.update(pipewire_monitor::read_changes(&mut output).unwrap()));
    assert!(!graph.contains_stream(before));
    assert!(graph.update(pipewire_monitor::read_changes(&mut output).unwrap()));
    let after = pipewire(graph.values(), &process).unwrap().streams[0].id;
    assert_eq!(after.index, before.index);
    assert!(graph.contains_stream(after));
    assert!(!graph.contains_stream(before));
}

#[test]
fn new_streams_get_muted_and_unhide_replays_each_original_state() {
    let mut desired = Desired {
        locked: HashSet::from(["app".into()]),
        ..Desired::default()
    };
    let server = Server::PipeWire(1);
    let stream = |index, muted| Stream {
        id: StreamId {
            server,
            index,
            serial: index.into(),
            pid: 20,
            started: 50,
        },
        muted,
        soft_muted: Some(muted),
        volume: Value::Null,
    };
    let directory = tempfile::tempdir().unwrap();
    let journal = directory.path().join("media-snapshots.json");
    let store = |saved: &HashMap<StreamId, Saved>| {
        let data = serde_json::to_vec(&saved.values().collect::<Vec<_>>()).unwrap();
        write_atomic(
            &journal,
            &journal.with_extension("tmp"),
            &data,
            WriteDurability::RenameOnly,
        )
        .is_ok()
    };
    let mut snapshots = Snapshots::default();
    let inventory = |streams: Vec<Stream>| Inventory {
        server,
        live: streams
            .iter()
            .map(|stream| (stream.id.index, stream.id.serial))
            .collect(),
        streams,
    };
    let commands = RefCell::new(Vec::new());
    let owner = |_| Some("app".into());
    let set = |stream: &Stream, mute, restoring| {
        commands
            .borrow_mut()
            .push((stream.id.index, mute, restoring));
        true
    };
    snapshots.reconcile(
        &desired,
        inventory(vec![stream(1, false)]),
        owner,
        store,
        set,
    );
    snapshots.reconcile(
        &desired,
        inventory(vec![stream(1, true), stream(2, true)]),
        owner,
        store,
        set,
    );
    snapshots = Snapshots::load(&journal);
    desired.locked.clear();
    snapshots.reconcile(
        &desired,
        inventory(vec![stream(1, true), stream(2, true)]),
        owner,
        store,
        set,
    );
    let commands = commands.into_inner();
    assert!(commands.contains(&(2, true, false)));
    assert_eq!(
        &commands[commands.len() - 2..],
        &[(1, false, true), (2, true, true)]
    );
    assert!(snapshots.saved.is_empty());
}

#[test]
fn writes_require_a_snapshot_and_a_reused_index_does_not_inherit_it() {
    let server = Server::Pulse(9);
    let inventory = |serial| Inventory {
        server,
        live: HashSet::from([(3, serial)]),
        streams: vec![Stream {
            id: StreamId {
                server,
                index: 3,
                serial,
                pid: 30,
                started: 70,
            },
            muted: serial == 1,
            soft_muted: None,
            volume: Value::Null,
        }],
    };
    let mut desired = Desired {
        locked: HashSet::from(["app".into()]),
        ..Desired::default()
    };
    let mut snapshots = Snapshots::default();
    let no_write = |_: &Stream, _, _| panic!("unexpected stream change");
    let owner = |_| Some("app".into());
    snapshots.reconcile(&desired, inventory(1), owner, |_| false, no_write);
    assert!(snapshots.saved.is_empty());
    snapshots.reconcile(&desired, inventory(1), owner, |_| true, no_write);
    desired.locked.clear();
    snapshots.reconcile(&desired, inventory(2), owner, |_| true, no_write);
    assert!(snapshots.saved.is_empty());
}

#[test]
fn a_failed_unmute_is_retried_without_replacing_the_snapshot() {
    let server = Server::Pulse(7);
    let stream = |muted| Inventory {
        server,
        live: HashSet::from([(8, 15)]),
        streams: vec![Stream {
            id: StreamId {
                server,
                index: 8,
                serial: 15,
                pid: 30,
                started: 70,
            },
            muted,
            soft_muted: None,
            volume: Value::Null,
        }],
    };
    let mut desired = Desired {
        locked: HashSet::from(["app".into()]),
        ..Desired::default()
    };
    let mut snapshots = Snapshots::default();
    let owner = |_| Some("app".into());
    snapshots.reconcile(
        &desired,
        stream(false),
        owner,
        |_| true,
        |_, mute, restore| mute && !restore,
    );
    desired.locked.clear();
    snapshots.reconcile(
        &desired,
        Inventory {
            server,
            live: HashSet::from([(8, 15)]),
            streams: Vec::new(),
        },
        owner,
        |_| true,
        |_, _, _| panic!("mute state unavailable"),
    );
    assert_eq!(snapshots.saved.len(), 1);
    snapshots.reconcile(&desired, stream(true), owner, |_| true, |_, _, _| false);
    assert_eq!(snapshots.saved.len(), 1);
    snapshots.reconcile(
        &desired,
        stream(true),
        owner,
        |_| true,
        |_, mute, restore| !mute && restore,
    );
    assert!(snapshots.saved.is_empty());
}

#[test]
fn a_new_ownership_conflict_restores_the_saved_mute_while_the_app_stays_locked() {
    let server = Server::Pulse(7);
    let id = StreamId {
        server,
        index: 8,
        serial: 15,
        pid: 30,
        started: 70,
    };
    let inventory = |muted| Inventory {
        server,
        live: HashSet::from([(id.index, id.serial)]),
        streams: vec![Stream {
            id,
            muted,
            soft_muted: None,
            volume: Value::Null,
        }],
    };
    let mut desired = Desired {
        locked: HashSet::from(["app".into()]),
        protected: HashSet::from(["app".into()]),
        version: (1, 1),
        windows: HashMap::from([(id.pid, (id.started, "app".into()))]),
        ..Desired::default()
    };
    let processes = |pid| (pid == id.pid).then(|| process(1, id.started, "/session-1.scope"));
    let mut snapshots = Snapshots::default();
    let changes = RefCell::new(Vec::new());
    let set = |_: &Stream, mute, restoring| {
        changes.borrow_mut().push((mute, restoring));
        true
    };
    snapshots.reconcile(
        &desired,
        inventory(false),
        |pid| owner(&desired, &processes, pid),
        |_| true,
        set,
    );

    let starting = Desired {
        locked: desired.locked.clone(),
        ..Desired::default()
    };
    snapshots.reconcile(&starting, inventory(true), |_| None, |_| true, set);
    assert!(snapshots.saved.contains_key(&id));
    assert_eq!(*changes.borrow(), [(true, false)]);

    desired.version = (1, 2);
    desired.windows.insert(id.pid, (id.started, String::new()));
    snapshots.reconcile(
        &desired,
        inventory(true),
        |pid| owner(&desired, &processes, pid),
        |_| true,
        set,
    );
    assert!(snapshots.saved.is_empty());
    snapshots.reconcile(
        &desired,
        inventory(false),
        |pid| owner(&desired, &processes, pid),
        |_| true,
        set,
    );
    assert_eq!(changes.into_inner(), [(true, false), (false, true)]);
}

struct MockPlayer {
    status: &'static str,
    can_pause: bool,
    pauses: Arc<AtomicUsize>,
}

#[zbus::interface(name = "org.mpris.MediaPlayer2.Player")]
impl MockPlayer {
    #[zbus(property)]
    fn playback_status(&self) -> &str {
        self.status
    }

    #[zbus(property)]
    fn can_pause(&self) -> bool {
        self.can_pause
    }

    fn pause(&self) {
        self.pauses.fetch_add(1, Ordering::Relaxed);
    }
}

struct PrivateBus(Child);

impl Drop for PrivateBus {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
#[ignore = "requires dbus-daemon for a private session bus"]
fn mpris_pauses_only_playing_pausable_players_owned_by_a_locked_process() {
    let directory = tempfile::tempdir().unwrap();
    let mut bus = PrivateBus(
        Command::new("/usr/bin/dbus-daemon")
            .args(["--session", "--nofork", "--print-address=1"])
            .arg(format!(
                "--address=unix:tmpdir={}",
                directory.path().display()
            ))
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut output = BufReader::new(bus.0.stdout.take().unwrap());
    let mut address = String::new();
    output.read_line(&mut address).unwrap();
    let builder = || {
        zbus::blocking::connection::Builder::address(address.trim())
            .unwrap()
            .method_timeout(Duration::from_secs(2))
    };
    let mut players = Vec::new();
    for (name, status, can_pause) in [
        ("playing", "Playing", true),
        ("paused", "Paused", true),
        ("cannot_pause", "Playing", false),
    ] {
        let pauses = Arc::new(AtomicUsize::new(0));
        let player = builder()
            .name(format!("org.mpris.MediaPlayer2.{name}"))
            .unwrap()
            .serve_at(
                "/org/mpris/MediaPlayer2",
                MockPlayer {
                    status,
                    can_pause,
                    pauses: pauses.clone(),
                },
            )
            .unwrap()
            .build()
            .unwrap();
        players.push((player, pauses));
    }
    players[0]
        .0
        .request_name("org.mpris.MediaPlayer2.alias")
        .unwrap();
    let caller = builder().build().unwrap();
    pause_players(&caller, &|_| false).unwrap();
    assert!(
        players
            .iter()
            .all(|(_, pauses)| pauses.load(Ordering::Relaxed) == 0)
    );
    pause_players(&caller, &|pid| pid == std::process::id()).unwrap();
    assert_eq!(players[0].1.load(Ordering::Relaxed), 1);
    assert_eq!(players[1].1.load(Ordering::Relaxed), 0);
    assert_eq!(players[2].1.load(Ordering::Relaxed), 0);
}
