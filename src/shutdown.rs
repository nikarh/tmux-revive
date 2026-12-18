//! The save at shutdown: a logind "delay" inhibitor makes logind wait (up to its
//! `InhibitDelayMaxSec`, 5 s by default) after announcing `PrepareForShutdown(true)` until the lock
//! is released. The daemon saves in that window, then releases it.

use std::io;
use std::os::fd::OwnedFd;
use std::sync::mpsc::{self, Sender};
use std::thread;
use std::time::Duration;

use tracing::{debug, info, warn};

use crate::daemon::Event;
use crate::dbus::Bus;

const LOGIN1: &str = "org.freedesktop.login1";
const LOGIN1_PATH: &str = "/org/freedesktop/login1";
const MANAGER: &str = "org.freedesktop.login1.Manager";

/// How long logind is kept waiting at most, below its default `InhibitDelayMaxSec` of 5 s.
const SAVE_TIMEOUT: Duration = Duration::from_secs(4);

pub fn spawn(events: Sender<Event>) {
    let started = thread::Builder::new()
        .name("shutdown".into())
        .spawn(move || {
            loop {
                match watch(&events) {
                    Ok(()) => return,
                    Err(e) => {
                        warn!("watching for shutdown: {e}; trying again in 30 s");
                        thread::sleep(Duration::from_secs(30));
                    }
                }
            }
        });
    if let Err(e) = started {
        warn!("could not watch for shutdown: {e}");
    }
}

/// Watches until the daemon is gone (Ok) or the bus fails (Err).
fn watch(events: &Sender<Event>) -> io::Result<()> {
    let mut bus = Bus::system()?;
    bus.call(
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
        "AddMatch",
        &[&format!(
            "type='signal',path='{LOGIN1_PATH}',interface='{MANAGER}',member='PrepareForShutdown'"
        )],
    )?;
    // Held, never read: closing it releases the lock.
    let mut _lock = inhibit(&mut bus);
    loop {
        let m = bus.next_signal()?;
        debug!(
            interface = m.interface.as_deref(),
            member = m.member.as_deref(),
            "signal"
        );
        if m.interface.as_deref() != Some(MANAGER)
            || m.member.as_deref() != Some("PrepareForShutdown")
        {
            continue;
        }
        if m.first_u32() == Some(1) {
            let (ack, done) = mpsc::channel();
            if events.send(Event::Shutdown(ack)).is_err() {
                return Ok(());
            }
            if done.recv_timeout(SAVE_TIMEOUT).is_err() {
                warn!("the save at shutdown didn't finish in {SAVE_TIMEOUT:?}");
            }
            // Releasing the lock lets the shutdown go on.
            _lock = None;
        } else {
            // The shutdown was cancelled: be ready for the next one.
            _lock = inhibit(&mut bus);
        }
    }
}

/// Takes a delay inhibitor lock: logind waits for it to be closed before shutting down.
fn inhibit(bus: &mut Bus) -> Option<OwnedFd> {
    match bus.call(
        LOGIN1,
        LOGIN1_PATH,
        MANAGER,
        "Inhibit",
        &["shutdown", "tmux-revive", "Saving tmux sessions", "delay"],
    ) {
        Ok(m) => {
            let fd = m.fds.into_iter().next();
            if fd.is_some() {
                info!("holding a shutdown delay lock");
            } else {
                warn!("logind returned no lock");
            }
            fd
        }
        Err(e) => {
            warn!("no shutdown delay lock (the save at shutdown may come too late): {e}");
            None
        }
    }
}
