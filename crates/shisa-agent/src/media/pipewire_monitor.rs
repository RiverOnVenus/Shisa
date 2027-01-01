use super::{MAX_OUTPUT, SharedMediaState, StreamId, number, pipewire_server};
use serde::Deserialize;
use serde_json::Value;
use shisa_core::commands::{self, Tool};
use std::collections::HashMap;
use std::io::{self, BufReader, Read};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

#[derive(Clone, Default)]
pub(super) struct Graph {
    objects: HashMap<u64, Value>,
}

impl Graph {
    pub(super) fn values(&self) -> std::collections::hash_map::Values<'_, u64, Value> {
        self.objects.values()
    }

    pub(super) fn update(&mut self, changes: Vec<Value>) -> bool {
        let mut changed = false;
        for item in changes {
            let Some(id) = number(&item["id"]) else {
                continue;
            };
            match item["type"].as_str() {
                Some("PipeWire:Interface:Core" | "PipeWire:Interface:Client") => {}
                Some("PipeWire:Interface:Node")
                    if item["info"]["props"]["media.class"] == "Stream/Output/Audio" => {}
                _ => {
                    changed |= self.objects.remove(&id).is_some();
                    continue;
                }
            }
            if self.objects.get(&id) != Some(&item) {
                self.objects.insert(id, item);
                changed = true;
            }
        }
        changed
    }

    pub(super) fn contains_stream(&self, id: StreamId) -> bool {
        self.objects.get(&0).and_then(pipewire_server) == Some(id.server)
            && self.objects.get(&u64::from(id.index)).is_some_and(|node| {
                number(&node["info"]["props"]["object.serial"]) == Some(id.serial)
            })
    }
}

fn publish(shared: &SharedMediaState, graph: Option<Arc<Graph>>) {
    let mut state = shared.0.lock().unwrap();
    state.graph = graph;
    state.graph_revision = state.graph_revision.wrapping_add(1);
    shared.1.notify_all();
}

pub(super) fn read_changes(reader: &mut impl Read) -> serde_json::Result<Vec<Value>> {
    Vec::deserialize(&mut serde_json::Deserializer::from_reader(
        reader.take(MAX_OUTPUT + 1),
    ))
}

fn monitor(shared: &SharedMediaState) -> io::Result<()> {
    let parent = std::process::id();
    let stdbuf = commands::resolve(Tool::Stdbuf)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "stdbuf not found"))?;
    let pw_dump = commands::resolve(Tool::PwDump)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "pw-dump not found"))?;
    let mut command = Command::new(stdbuf);
    command
        .arg("-oL")
        .arg(pw_dump)
        .args(["--monitor", "--no-colors"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped());
    // SAFETY: The closure runs in the forked child before `exec` and only
    // invokes async-signal-safe syscalls (`prctl`, `getppid`) and non-allocating
    // static error construction.
    unsafe {
        command.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) != 0 {
                return Err(io::Error::last_os_error());
            }
            if libc::getppid() as u32 != parent {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "media agent exited",
                ));
            }
            Ok(())
        });
    }
    let mut child = command.spawn()?;
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let mut graph = Graph::default();
    while let Ok(changes) = read_changes(&mut reader) {
        if graph.update(changes) {
            publish(shared, Some(Arc::new(graph.clone())));
        }
    }
    publish(shared, None);
    let _ = child.kill();
    child.wait()?;
    Ok(())
}

pub(super) fn watch(shared: &SharedMediaState) {
    loop {
        let _ = monitor(shared);
        thread::sleep(Duration::from_secs(5));
    }
}
