//! The daemon ends soon when its session does. Each test runs the real program on buses,
//! a home folder and a compositor socket of its own.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use zbus::names::{BusName, OwnedUniqueName};

const NAME: &str = "com.system76.CosmicSettingsDaemon";
/// The daemon allows itself about a second; the rest is for a busy machine.
const SOON: Duration = Duration::from_secs(4);

const BUS_CONFIG: &str = r#"<busconfig>
  <type>session</type>
  <listen>unix:dir=/tmp</listen>
  <auth>EXTERNAL</auth>
  <policy context="default">
    <allow send_destination="*" eavesdrop="true"/>
    <allow eavesdrop="true"/>
    <allow own="*"/>
  </policy>
</busconfig>"#;

struct Process(Child);

impl Drop for Process {
    fn drop(&mut self) {
        _ = self.0.kill();
        _ = self.0.wait();
    }
}

fn start_bus(dir: &Path) -> (Process, String) {
    let config = dir.join("bus.conf");
    std::fs::write(&config, BUS_CONFIG).unwrap();
    let mut bus = Command::new("dbus-daemon")
        .arg(format!("--config-file={}", config.display()))
        .args(["--nofork", "--print-address=1"])
        .stdout(Stdio::piped())
        .spawn()
        .expect("the tests need dbus-daemon on PATH");
    let mut address = String::new();
    BufReader::new(bus.stdout.take().unwrap())
        .read_line(&mut address)
        .unwrap();
    (Process(bus), address.trim().to_owned())
}

/// The daemon loads libwayland while it runs, and a Nix build has it on no default path.
fn library_path() -> String {
    let found = Command::new("pkg-config")
        .args(["--variable=libdir", "wayland-client"])
        .output()
        .map(|found| String::from_utf8_lossy(&found.stdout).trim().to_owned());
    [std::env::var("LD_LIBRARY_PATH").ok(), found.ok()]
        .into_iter()
        .flatten()
        .filter(|path| !path.is_empty())
        .collect::<Vec<_>>()
        .join(":")
}

struct Session {
    daemon: Process,
    compositor: UnixListener,
    bus: zbus::fdo::DBusProxy<'static>,
    buses: Vec<Process>,
    _dir: tempfile::TempDir,
}

impl Session {
    /// Starts the daemon after `prepare` has seen its config folder, and waits for its name.
    async fn start(prepare: impl FnOnce(&Path)) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        for folder in [&config, &dir.path().join("state")] {
            std::fs::create_dir_all(folder.join("cosmic")).unwrap();
        }
        prepare(&config.join("cosmic"));

        let (session_bus, session_address) = start_bus(dir.path());
        let (system_bus, system_address) = start_bus(dir.path());
        let compositor = UnixListener::bind(dir.path().join("wayland-1")).unwrap();
        let bus = zbus::connection::Builder::address(session_address.as_str())
            .unwrap()
            .build()
            .await
            .unwrap();
        let bus = zbus::fdo::DBusProxy::new(&bus).await.unwrap();

        let daemon = Command::new(env!("CARGO_BIN_EXE_cosmic-settings-daemon"))
            .env("HOME", dir.path())
            .env("XDG_CONFIG_HOME", &config)
            .env("XDG_STATE_HOME", dir.path().join("state"))
            .env("XDG_DATA_HOME", dir.path().join("data"))
            .env("XDG_RUNTIME_DIR", dir.path())
            .env("WAYLAND_DISPLAY", "wayland-1")
            .env_remove("WAYLAND_SOCKET")
            .env("LD_LIBRARY_PATH", library_path())
            .env("DBUS_SESSION_BUS_ADDRESS", session_address)
            .env("DBUS_SYSTEM_BUS_ADDRESS", system_address)
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let session = Self {
            daemon: Process(daemon),
            compositor,
            bus,
            buses: vec![session_bus, system_bus],
            _dir: dir,
        };
        session.owner_other_than(None).await;
        session
    }

    async fn owner_other_than(&self, old: Option<&OwnedUniqueName>) -> OwnedUniqueName {
        let started = Instant::now();
        loop {
            let owner = self.bus.get_name_owner(BusName::try_from(NAME).unwrap());
            if let Ok(owner) = owner.await
                && Some(&owner) != old
            {
                return owner;
            }
            assert!(
                started.elapsed() < Duration::from_secs(20),
                "the daemon did not start"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    fn signal(&self, signal: i32) {
        let pid = i32::try_from(self.daemon.0.id()).unwrap();
        // SAFETY: `kill` takes no memory from us, and the daemon has not been waited for.
        assert_eq!(unsafe { libc::kill(pid, signal) }, 0);
    }

    async fn assert_ends_soon(mut self, after: &str) {
        let asked = Instant::now();
        while self.daemon.0.try_wait().unwrap().is_none() {
            assert!(asked.elapsed() < SOON, "still running after {after}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// Answers the daemon's first roundtrip with an empty registry.
    fn accept_wayland_client(&self) -> UnixStream {
        let (mut client, _) = self.compositor.accept().unwrap();
        // get_registry(new id) and sync(new id), three words each.
        let mut requests = [0; 24];
        client.read_exact(&mut requests).unwrap();
        let callback = &requests[20..];
        let done = [callback, &(12_u32 << 16).to_ne_bytes(), &[0; 4]].concat();
        client.write_all(&done).unwrap();
        client
    }
}

/// logind sends both to every process of a session it ends.
#[tokio::test]
async fn sigterm_with_sighup_does_not_start_it_again() {
    // Which of the two the daemon saw first used to be chance.
    for round in 1..=12 {
        let session = Session::start(|_| {}).await;
        for signal in [libc::SIGSTOP, libc::SIGTERM, libc::SIGHUP, libc::SIGCONT] {
            session.signal(signal);
        }
        session
            .assert_ends_soon(&format!("SIGTERM and SIGHUP, round {round}"))
            .await;
    }
}

#[tokio::test]
async fn sigterm_after_sighup_ends_it() {
    let session = Session::start(|_| {}).await;
    session.signal(libc::SIGHUP);
    tokio::time::sleep(Duration::from_millis(50)).await;
    session.signal(libc::SIGTERM);
    session.assert_ends_soon("SIGHUP and then SIGTERM").await;
}

#[tokio::test]
async fn sighup_alone_starts_it_again() {
    let session = Session::start(|_| {}).await;
    let first = session.owner_other_than(None).await;
    session.signal(libc::SIGHUP);
    session.owner_other_than(Some(&first)).await;
    session.signal(libc::SIGTERM);
    session.assert_ends_soon("SIGTERM to the second copy").await;
}

#[tokio::test]
async fn sigterm_ends_it_while_a_read_blocks() {
    let session = Session::start(|config| {
        let mode = config.join("com.system76.CosmicTheme.Mode/v1");
        std::fs::create_dir_all(&mode).unwrap();
        // Opening a FIFO nobody writes to never returns.
        let made = Command::new("mkfifo").arg(mode.join("is_dark")).status();
        assert!(made.unwrap().success());
    })
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    session.signal(libc::SIGTERM);
    session.assert_ends_soon("SIGTERM during a read").await;
}

#[tokio::test]
async fn it_ends_with_its_compositor() {
    let session = Session::start(|_| {}).await;
    let client = session.accept_wayland_client();
    tokio::time::sleep(Duration::from_millis(200)).await;
    drop(client);
    session.assert_ends_soon("the compositor closed").await;
}

#[tokio::test]
async fn sigterm_ends_it_after_its_buses() {
    let mut session = Session::start(|_| {}).await;
    session.buses.clear();
    tokio::time::sleep(Duration::from_millis(200)).await;
    session.signal(libc::SIGTERM);
    session.assert_ends_soon("the buses and SIGTERM").await;
}
