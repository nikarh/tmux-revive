//! The long-running mode: a control connection to the server for as long as the server runs. It
//! restores when the server has just started, checks for changes on a timer and soon after tmux
//! reports one (a window or session added, closed or renamed), writes a save only when something
//! changed, and saves once more when the machine shuts down. When the server exits, it waits for
//! a server to come back on the same socket, and connects to that one.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use tracing::{debug, info, warn};

use crate::agents::Env;
use crate::error::{Error, Result};
use crate::panes::RestartRules;
use crate::procfs::Proc;
use crate::restore;
use crate::shutdown;
use crate::snapshot;
use crate::store::Store;
use crate::tmux::{self, Control, Note, Socket};

#[expect(clippy::struct_excessive_bools, reason = "one per command-line switch")]
pub struct Config {
    pub socket: Socket,
    pub dir: PathBuf,
    pub home: PathBuf,
    /// How often to check for changes.
    pub interval: Duration,
    /// How long after tmux reports a change to check.
    pub debounce: Duration,
    pub keep: usize,
    pub capture: bool,
    pub restore: bool,
    pub shutdown_save: bool,
    pub rules: RestartRules,
    pub type_others: bool,
}

pub enum Event {
    /// A note of the connection with this number: one that has ended may still have some queued.
    Tmux(u64, Note),
    /// The machine is shutting down: save, then answer.
    Shutdown(Sender<()>),
}

/// Set on the server once a daemon has seen it, so that a daemon started again later (a config
/// reload, an update) doesn't restore into it. A new server doesn't have it.
const SEEN: &str = "@revive-seen";

/// How often to look whether the server is there, while it isn't: a `connect()` to its socket,
/// which starts no process.
const SOCKET_POLL: Duration = Duration::from_millis(500);

/// How long to wait before attaching again when the server is there but attaching failed (it has
/// no session yet, as when the daemon is started from the configuration before `new-session` made
/// one): first, and at most, doubling in between. Each try starts a tmux client.
const ATTACH_RETRY: (Duration, Duration) = (Duration::from_millis(200), Duration::from_secs(10));

/// How long after a restore the first check waits.
const RESTORE_GRACE: Duration = Duration::from_secs(5);

/// Runs until it fails; the caller holds `daemon.lock`.
pub fn run(store: &Store, cfg: &Config) -> Result<()> {
    let (tx, rx) = mpsc::channel::<Event>();
    if cfg.shutdown_save {
        shutdown::spawn(tx.clone());
    }
    let proc = Proc::default();
    let env = Env {
        proc: &proc,
        home: &cfg.home,
    };
    let mut generation = 0;
    loop {
        generation += 1;
        // After a server exits, its socket answers for a moment longer.
        let pause = if generation == 1 {
            Duration::ZERO
        } else {
            SOCKET_POLL
        };
        let mut control = wait_for_server(&cfg.socket, &tx, &rx, generation, pause);
        info!(socket = %cfg.socket.path.display(), dir = %cfg.dir.display(), "connected");
        match serve(&mut control, &rx, generation, store, &env, cfg) {
            Ok(()) => {}
            Err(e) if connection_lost(&e) => debug!("{e}"),
            Err(e) => return Err(e),
        }
        drop(control);
        info!("the tmux server is gone: waiting for it to come back");
    }
}

/// Connects, waiting as long as it takes for the server to be there and have a session. Answers a
/// shutdown meanwhile: with no server there is nothing to save.
fn wait_for_server(
    socket: &Socket,
    tx: &Sender<Event>,
    rx: &Receiver<Event>,
    generation: u64,
    pause: Duration,
) -> Control {
    let mut retry = ATTACH_RETRY.0;
    let mut logged = false;
    sleep_answering(rx, pause);
    loop {
        if socket.alive() {
            let tx = tx.clone();
            let sink: tmux::NoteSink = Box::new(move |n| {
                let _ = tx.send(Event::Tmux(generation, n));
            });
            match Control::connect(socket, Some(sink)) {
                Ok(c) => return c,
                Err(e) => debug!("attaching: {e}"),
            }
        } else {
            retry = ATTACH_RETRY.0;
            if !logged {
                info!("waiting for a tmux server at {}", socket.path.display());
                logged = true;
            }
        }
        sleep_answering(rx, if socket.alive() { retry } else { SOCKET_POLL });
        if socket.alive() {
            retry = (retry * 2).min(ATTACH_RETRY.1);
        }
    }
}

/// Sleeps, but answers a shutdown at once: with no connection there is nothing to save.
fn sleep_answering(rx: &Receiver<Event>, wait: Duration) {
    let until = Instant::now() + wait;
    while let Some(left) = until.checked_duration_since(Instant::now()) {
        match rx.recv_timeout(left) {
            Ok(Event::Shutdown(ack)) => {
                info!("shutting down: no tmux server, nothing to save");
                let _ = ack.send(());
            }
            Ok(Event::Tmux(..)) => {}
            Err(_) => break,
        }
    }
}

/// Restores into a server it hasn't seen, then saves on changes until the connection ends (`Ok`)
/// or fails.
fn serve(
    control: &mut Control,
    rx: &Receiver<Event>,
    generation: u64,
    store: &Store,
    env: &Env,
    cfg: &Config,
) -> Result<()> {
    let seen = control
        .lines(&format!("show-options -gqv {SEEN}"))?
        .first()
        .is_some_and(|v| !v.is_empty());
    let mut due = Instant::now();
    if !seen {
        control.run(&format!("set-option -g {SEEN} 1"))?;
        if cfg.restore {
            match restore_fresh(control, store, env, cfg) {
                // Give the restored programs a moment to start before the first check.
                Ok(true) => due += RESTORE_GRACE,
                Ok(false) => {}
                Err(e) if connection_lost(&e) => return Err(e),
                Err(e) => warn!("restoring: {e}"),
            }
        }
    }
    loop {
        let wait = due.saturating_duration_since(Instant::now());
        match rx.recv_timeout(wait) {
            Ok(Event::Tmux(g, _)) if g != generation => {}
            Ok(Event::Tmux(_, Note::Exit)) | Err(RecvTimeoutError::Disconnected) => return Ok(()),
            Ok(Event::Tmux(_, Note::Notification(n))) => {
                if triggers_save(&n) {
                    debug!("{n}");
                    due = due.min(Instant::now() + cfg.debounce);
                }
            }
            Ok(Event::Shutdown(ack)) => {
                info!("shutting down: saving");
                let saved = save(control, store, env, cfg);
                let _ = ack.send(());
                saved?;
            }
            Err(RecvTimeoutError::Timeout) => {
                save(control, store, env, cfg)?;
                due = Instant::now() + cfg.interval;
            }
        }
    }
}

/// Whether the error means the connection to the server has ended.
fn connection_lost(e: &Error) -> bool {
    matches!(
        e,
        Error::Tmux(tmux::Error::Closed | tmux::Error::Write(_) | tmux::Error::Timeout(_))
    )
}

/// Notifications about the structure of sessions; not output, paste buffers or subscriptions.
fn triggers_save(n: &str) -> bool {
    let name = n.split_whitespace().next().unwrap_or_default();
    !matches!(
        name,
        "%output"
            | "%extended-output"
            | "%pause"
            | "%continue"
            | "%paste-buffer-changed"
            | "%paste-buffer-deleted"
            | "%subscription-changed"
            | "%message"
            | "%config-error"
            | "%client-detached"
            | "%client-session-changed"
    )
}

/// Writes a save if anything changed. A tmux error that isn't the connection ending is logged:
/// the next check tries again.
fn save(control: &mut Control, store: &Store, env: &Env, cfg: &Config) -> Result<()> {
    match snapshot::take(control, env, cfg.capture) {
        Ok(taken) if taken.snapshot.is_empty() => {
            debug!("nothing to save: no session has more than an idle shell");
            Ok(())
        }
        Ok(taken) => {
            match store.write(&taken, cfg.keep) {
                Ok(Some(path)) => info!(
                    panes = taken.snapshot.pane_count(),
                    "saved {}",
                    path.display()
                ),
                Ok(None) => debug!("unchanged"),
                Err(e) => warn!("saving: {e}"),
            }
            Ok(())
        }
        Err(e @ (tmux::Error::Closed | tmux::Error::Write(_))) => Err(e.into()),
        Err(e) => {
            warn!("reading the server's state: {e}");
            Ok(())
        }
    }
}

/// Restores the newest save if the server holds nothing yet (a lone idle shell per session).
/// Returns whether it restored.
fn restore_fresh(control: &mut Control, store: &Store, env: &Env, cfg: &Config) -> Result<bool> {
    let now = snapshot::take(control, env, false)?;
    if !now.snapshot.is_empty() {
        info!("the server already has windows: not restoring");
        return Ok(false);
    }
    let Some((source, snap)) = newest(store, &cfg.socket)? else {
        info!("nothing to restore");
        return Ok(false);
    };
    let options = restore::Options {
        rules: &cfg.rules,
        type_others: cfg.type_others,
        store,
        env,
        prompt_timeout: Duration::from_secs(5),
    };
    let report = restore::restore(control, &snap, &options)?;
    info!(
        from = %source.display(),
        sessions = ?report.restored,
        skipped = ?report.skipped,
        panes = report.panes,
        "restored"
    );
    Ok(true)
}

/// The newest save; for tmux's default socket with no save yet, tmux-resurrect's `last`.
pub fn newest(store: &Store, socket: &Socket) -> Result<Option<(PathBuf, snapshot::Snapshot)>> {
    if let Some(path) = store.last() {
        let snap = Store::load(&path)?;
        return Ok(Some((path, snap)));
    }
    if socket.name() == "default"
        && let Some(path) = crate::resurrect::default_last()
    {
        let snap = crate::resurrect::load(&path).map_err(crate::error::io(&path))?;
        info!(
            "no save of its own yet: using tmux-resurrect's {}",
            path.display()
        );
        return Ok(Some((path, snap)));
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notifications_that_trigger() {
        assert!(triggers_save("%window-add @3"));
        assert!(triggers_save("%layout-change @1 {...}"));
        assert!(triggers_save("%sessions-changed"));
        assert!(!triggers_save("%paste-buffer-changed buffer0"));
        assert!(!triggers_save("%output %1 x"));
    }
}
