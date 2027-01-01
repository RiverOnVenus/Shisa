//! Latency report for the desktop and D-Bus paths the settings window reads.
//!
//! Starts a private system bus and serves the daemon interface in this
//! process, so the measurement needs neither root nor a live session. Run it
//! with `cargo run --release -p shisad --example perf_ui`.

use shisa_core::dbus::ManagerProxyBlocking;
use shisad::activity;
use shisad::bus;
use shisad::diag::Diag;
use shisad::events::Events;
use shisad::folders;
use shisad::policy::{Policy, State};
use std::collections::HashMap;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const ITERATIONS: usize = 200;
const LIST_BUDGET_US: (f64, f64) = (300.0, 1500.0);
const RESOLVE_BUDGET_US: (f64, f64) = (200.0, 800.0);
const RESOLVE_INDEX_BUDGET_US: (f64, f64) = (600.0, 2500.0);
const APPS_BUDGET_US: (f64, f64) = (150.0, 600.0);

struct PrivateBus {
    dir: PathBuf,
    daemon: Child,
}

impl PrivateBus {
    fn start() -> Self {
        let dir = std::env::temp_dir().join(format!("shisa-perf-ui-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let socket = dir.join("bus.sock");
        let config = dir.join("bus.conf");
        let xml = format!(
            r#"<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>system</type>
  <listen>unix:path={}</listen>
  <auth>EXTERNAL</auth>
  <policy context="default">
    <allow user="*"/>
    <allow send_destination="*" eavesdrop="true"/>
    <allow eavesdrop="true"/>
    <allow own="*"/>
  </policy>
</busconfig>
"#,
            socket.display()
        );
        std::fs::write(&config, xml).unwrap();
        let daemon = Command::new("dbus-daemon")
            .args(["--config-file", &config.to_string_lossy(), "--nofork"])
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("dbus-daemon");
        // Each invocation is its own process, so setting the address cannot
        // race another test in this binary.
        unsafe {
            std::env::set_var(
                "DBUS_SYSTEM_BUS_ADDRESS",
                format!("unix:path={}", socket.display()),
            )
        };
        while !socket.exists() {
            std::thread::sleep(Duration::from_millis(5));
        }
        Self { dir, daemon }
    }
}

impl Drop for PrivateBus {
    fn drop(&mut self) {
        let _ = self.daemon.kill();
        let _ = self.daemon.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn report(name: &str, mut samples: Vec<Duration>, budget_us: (f64, f64), passed: &mut bool) {
    samples.sort_unstable();
    let n = samples.len();
    let at = |percent: usize| samples[(n * percent / 100).min(n - 1)].as_secs_f64() * 1e6;
    let p50 = at(50);
    let p99 = at(99);
    let max = samples[n - 1].as_secs_f64() * 1e6;
    println!("{name:<40} {n:>7} {p50:>10.3} {p99:>10.3} {max:>10.3}");
    let (p50_limit, p99_limit) = budget_us;
    if p50 > p50_limit || p99 > p99_limit {
        eprintln!("{name}: exceeds latency budget (p50 <= {p50_limit} µs, p99 <= {p99_limit} µs)");
        *passed = false;
    }
}

fn timed<T>(iterations: usize, mut call: impl FnMut() -> T) -> Vec<Duration> {
    let mut samples = Vec::with_capacity(iterations);
    for _ in 0..iterations {
        let start = Instant::now();
        std::hint::black_box(call());
        samples.push(start.elapsed());
    }
    samples
}

fn main() -> std::process::ExitCode {
    let mut passed = true;
    println!(
        "{:<40} {:>7} {:>10} {:>10} {:>10}",
        "benchmark", "calls", "p50_us", "p99_us", "max_us"
    );
    let bus = PrivateBus::start();
    let state = Arc::new(Mutex::new(State::default()));
    state.lock().unwrap().set_policy(Policy {
        users: HashMap::new(),
    });
    let events = Arc::new(Events::new().unwrap());
    let diag = Arc::new(Diag::new(PathBuf::from("/nonexistent")));
    let _sender = bus::spawn(
        state,
        events,
        Arc::new(activity::Log::default()),
        diag,
        Arc::new(Mutex::new(())),
        Arc::default(),
        folders::Client::new(bus.dir.join("folders"), bus.dir.join("folders.sock")),
    )
    .expect("serve the daemon interface");
    let (_connection, manager) = loop {
        if let Ok(connection) = zbus::blocking::Connection::system()
            && let Ok(manager) = ManagerProxyBlocking::new(&connection)
            && manager.list_apps().is_ok()
        {
            break (connection, manager);
        }
        std::thread::sleep(Duration::from_millis(10));
    };

    let start = Instant::now();
    let installed = manager.list_installed().expect("installed apps");
    println!(
        "list_installed cold: {:.1} us, {} rows",
        start.elapsed().as_secs_f64() * 1e6,
        installed.len()
    );
    report(
        "list_installed_warm",
        timed(ITERATIONS, || manager.list_installed().unwrap().len()),
        LIST_BUDGET_US,
        &mut passed,
    );
    let app = installed
        .first()
        .map(|row| row.id.clone())
        .unwrap_or_else(|| "shisa.test.missing".into());
    let start = Instant::now();
    let resolved = manager.resolve_app(&app).expect("resolve app");
    println!(
        "resolve_app cold: {:.1} us, {} paths",
        start.elapsed().as_secs_f64() * 1e6,
        resolved.paths.len()
    );
    report(
        "resolve_app_warm",
        timed(ITERATIONS, || manager.resolve_app(&app).unwrap()),
        RESOLVE_BUDGET_US,
        &mut passed,
    );
    let other = installed
        .get(1)
        .map(|row| row.id.clone())
        .unwrap_or_else(|| app.clone());
    report(
        "resolve_app_other_app",
        timed(ITERATIONS, || manager.resolve_app(&other).unwrap()),
        RESOLVE_INDEX_BUDGET_US,
        &mut passed,
    );
    report(
        "list_apps_warm",
        timed(ITERATIONS, || manager.list_apps().unwrap().len()),
        APPS_BUDGET_US,
        &mut passed,
    );

    if passed {
        std::process::ExitCode::SUCCESS
    } else {
        std::process::ExitCode::FAILURE
    }
}
