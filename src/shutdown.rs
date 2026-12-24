//! Ending the daemon, soon after it is asked to and whatever it is doing.
//!
//! logind ends a session with SIGTERM and SIGHUP together (`SendSIGHUP=yes`), so SIGHUP
//! starts the daemon again only when nothing else ends it: a copy started during a
//! sign-out never gets the SIGTERM and holds the session open until systemd kills it.

use std::io;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::{Notify, watch};
use tokio::time::{sleep, timeout};

/// How long SIGHUP waits for a SIGTERM or the end of the compositor.
const RESTART_GRACE: Duration = Duration::from_millis(250);
/// How long a clean end may take. Nothing is lost after it: settings are written to a
/// file beside the real one and renamed.
const CLEAN_END: Duration = Duration::from_millis(800);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum End {
    Stop,
    Restart,
}

#[derive(Clone)]
pub struct Shutdown {
    end: watch::Sender<Option<End>>,
    compositor_lost: Arc<Notify>,
    exe: Option<PathBuf>,
}

impl Shutdown {
    /// Follows the signals on a thread of its own, which ends the process when the rest
    /// of the daemon is stuck.
    pub fn watch() -> Self {
        let shutdown = Self {
            end: watch::Sender::new(None),
            compositor_lost: Arc::default(),
            exe: std::env::current_exe()
                .and_then(|exe| exe.canonicalize())
                .ok(),
        };
        let watcher = shutdown.clone();
        std::thread::spawn(move || {
            if let Err(err) = watcher.follow_signals() {
                log::error!("Failed to follow the signals that end the daemon: {err}");
            }
        });
        shutdown
    }

    /// Resolves once the daemon has to end.
    pub async fn asked(&self) {
        _ = self.end.subscribe().wait_for(Option::is_some).await;
    }

    /// The compositor this daemon was connected to is gone, and the session with it.
    pub fn compositor_lost(&self) {
        self.compositor_lost.notify_one();
    }

    /// Replaces this process with a new copy if that is what was asked for.
    pub fn restart_if_asked(&self) -> io::Result<()> {
        if *self.end.borrow() != Some(End::Restart) {
            return Ok(());
        }
        Err(match &self.exe {
            Some(exe) => std::process::Command::new(exe).exec(),
            None => io::ErrorKind::NotFound.into(),
        })
    }

    #[tokio::main(flavor = "current_thread")]
    async fn follow_signals(self) -> io::Result<()> {
        let mut sigterm = signal(SignalKind::terminate())?;
        let mut sigint = signal(SignalKind::interrupt())?;
        let mut sighup = signal(SignalKind::hangup())?;
        let mut stop = std::pin::pin!(async {
            tokio::select! {
                _ = sigterm.recv() => {}
                _ = sigint.recv() => {}
                () = self.compositor_lost.notified() => {}
            }
        });

        let restart = tokio::select! {
            biased;
            () = &mut stop => false,
            _ = sighup.recv() => timeout(RESTART_GRACE, &mut stop).await.is_err(),
        };
        if restart {
            self.end.send_replace(Some(End::Restart));
            if timeout(CLEAN_END, &mut stop).await.is_err() {
                _ = self.restart_if_asked();
                exit_now(1);
            }
        }
        self.end.send_replace(Some(End::Stop));
        sleep(CLEAN_END).await;
        exit_now(0)
    }
}

/// Ends the process without the exit handlers, which can wait for a stuck thread.
fn exit_now(code: i32) -> ! {
    // SAFETY: `_exit` takes no memory from us and does not return.
    unsafe { libc::_exit(code) }
}
