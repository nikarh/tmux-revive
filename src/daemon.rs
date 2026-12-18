//! The long-running mode: one control connection to the server for its whole life. It restores
//! when the server has just started, checks for changes on a timer and soon after tmux reports
//! one (a window or session added, closed or renamed), writes a save only when something
//! changed, and saves once more when the machine shuts down.

use std::path::PathBuf;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, Instant};

use tracing::{debug, info, warn};

use crate::agents::Env;
use crate::error::Result;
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
    Tmux(Note),
    /// The machine is shutting down: save, then answer.
    Shutdown(Sender<()>),
}

impl From<Note> for Event {
    fn from(n: Note) -> Self {
        Self::Tmux(n)
    }
}

/// Set on the server once a daemon has seen it, so that a daemon started again later (a config
/// reload, an update) doesn't restore into it.
const SEEN: &str = "@revive-seen";

/// How long to wait for the server to have a session: the daemon is started from the
/// configuration, before `new-session` has created one.
const CONNECT_WAIT: Duration = Duration::from_secs(30);

/// How long after a restore the first check waits.
const RESTORE_GRACE: Duration = Duration::from_secs(5);

pub fn run(cfg: &Config) -> Result<()> {
    let store = Store::open(&cfg.dir)?;
    let Some(_lock) = store.try_lock("daemon.lock")? else {
        info!("a daemon already runs for {}", cfg.socket.path.display());
        return Ok(());
    };
    let (tx, rx) = mpsc::channel::<Event>();
    let mut control = connect(&cfg.socket, &tx)?;
    info!(socket = %cfg.socket.path.display(), dir = %cfg.dir.display(), "connected");

    let proc = Proc::default();
    let env = Env {
        proc: &proc,
        home: &cfg.home,
    };
    let seen = control
        .lines(&format!("show-options -gqv {SEEN}"))?
        .first()
        .is_some_and(|v| !v.is_empty());
    let mut due = Instant::now();
    if !seen {
        control.run(&format!("set-option -g {SEEN} 1"))?;
        if cfg.restore && restore_fresh(&mut control, &store, &env, cfg)? {
            // Give the restored programs a moment to start before the first check.
            due += RESTORE_GRACE;
        }
    }
    if cfg.shutdown_save {
        shutdown::spawn(tx.clone());
    }
    drop(tx);

    loop {
        let wait = due.saturating_duration_since(Instant::now());
        match rx.recv_timeout(wait) {
            Ok(Event::Tmux(Note::Exit)) | Err(RecvTimeoutError::Disconnected) => {
                info!("the tmux server is gone");
                return Ok(());
            }
            Ok(Event::Tmux(Note::Notification(n))) => {
                if triggers_save(&n) {
                    debug!("{n}");
                    due = due.min(Instant::now() + cfg.debounce);
                }
            }
            Ok(Event::Shutdown(ack)) => {
                info!("shutting down: saving");
                save(&mut control, &store, &env, cfg)?;
                let _ = ack.send(());
            }
            Err(RecvTimeoutError::Timeout) => {
                save(&mut control, &store, &env, cfg)?;
                due = Instant::now() + cfg.interval;
            }
        }
    }
}

/// Connects, waiting for the server to have a session.
fn connect(socket: &Socket, tx: &Sender<Event>) -> Result<Control> {
    let deadline = Instant::now() + CONNECT_WAIT;
    loop {
        match Control::connect(socket, Some(tx.clone())) {
            Ok(c) => return Ok(c),
            Err(e) if Instant::now() < deadline => {
                debug!("waiting for the server: {e}");
                thread::sleep(Duration::from_millis(200));
            }
            Err(e) => return Err(e.into()),
        }
    }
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
