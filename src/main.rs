//! tmux-revive: saves tmux sessions and brings them back, with each pane's program and each coding
//! agent's conversation. A replacement for tmux-resurrect and tmux-continuum that starts no
//! processes to save.

mod agents;
mod daemon;
mod dbus;
mod error;
mod panes;
mod procfs;
mod restore;
mod resurrect;
mod shell;
mod shutdown;
mod snapshot;
mod store;
#[cfg(test)]
mod testutil;
mod time;
mod tmux;

use std::ffi::OsString;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use tracing::{error, info};

use crate::agents::Env;
use crate::error::{Error, Result};
use crate::panes::RestartRules;
use crate::procfs::Proc;
use crate::store::Store;
use crate::tmux::{Control, Socket};

const HELP: &str = "\
tmux-revive: save tmux sessions and bring them back

Usage: tmux-revive [OPTIONS] <COMMAND>

Commands:
  daemon   Stay connected to the server: restore when it has just started, save when something
           changed (checked on a timer and when tmux reports a change), save at shutdown. When
           the server exits, wait for the next one and restore into it. Meant to be started
           from tmux.conf (run-shell -b 'tmux-revive daemon') or as a systemd user service.
  save     Save now
  restore  Bring back the newest save (sessions that exist already are left alone)
  import   Save a tmux-resurrect save (default: its `last`) as a tmux-revive save
  list     List the saves, newest last

Server and saves:
  -L <name>              The tmux socket name, as tmux -L
  -S <path>              The tmux socket path, as tmux -S
                         (default: the server this runs in, else tmux's default)
  --dir <dir>            Where saves go (default: $XDG_DATA_HOME/tmux-revive/<socket name>)

Saving (daemon, save):
  --capture-contents     Save each pane's scrollback too (off by default: it can hold secrets)
  --keep <n>             Keep this many saves, newest first; identical saves aren't written [20]

Daemon:
  --interval <time>      How often to check for changes: 30s, 5m, ... [30s]
  --no-restore           Don't restore when the server has just started
  --no-shutdown-save     Don't hold a logind delay lock to save at shutdown

Restoring (daemon, restore):
  --file <file>          Restore this save instead of the newest (restore only)
  --restart <command>    Also start this program again (repeatable); a command prefix by words,
                         such as 'git log' or 'ssh'
  --no-default-restart   Restart only what --restart lists (no editors, pagers, monitors, log
                         followers)
  --no-type              Leave other commands out, rather than typed on the prompt

  --notify <client>      Show the outcome on this client's status line (save, restore; for key
                         bindings: run-shell -b 'tmux-revive save --notify \"#{client_name}\"')

  -h, --help             This help
  -V, --version          The version

Logging: RUST_LOG (default info). The daemon logs to <dir>/daemon.log.
";

fn version() -> String {
    format!(
        "tmux-revive {}{}",
        env!("CARGO_PKG_VERSION"),
        option_env!("TMUX_REVIVE_VERSION_SUFFIX").unwrap_or("")
    )
}

#[expect(clippy::struct_excessive_bools, reason = "one per command-line switch")]
struct Cli {
    command: String,
    socket: Socket,
    dir: Option<PathBuf>,
    capture: bool,
    keep: usize,
    interval: Duration,
    restore: bool,
    shutdown_save: bool,
    file: Option<PathBuf>,
    rules: RestartRules,
    type_others: bool,
    import: Option<PathBuf>,
    notify: Option<String>,
}

fn usage(msg: impl std::fmt::Display) -> Error {
    Error::Usage(format!("{msg} (see tmux-revive --help)"))
}

fn parse(args: Vec<OsString>) -> Result<Option<Cli>> {
    let mut a = pico_args::Arguments::from_vec(args);
    if a.contains(["-h", "--help"]) {
        let _ = std::io::stdout().write_all(HELP.as_bytes());
        return Ok(None);
    }
    if a.contains(["-V", "--version"]) {
        let _ = writeln!(std::io::stdout(), "{}", version());
        return Ok(None);
    }
    let name: Option<String> = a.opt_value_from_str("-L").map_err(usage)?;
    let path: Option<PathBuf> = a.opt_value_from_str("-S").map_err(usage)?;
    let dir = a.opt_value_from_str("--dir").map_err(usage)?;
    let capture = a.contains("--capture-contents");
    let keep = a.opt_value_from_str("--keep").map_err(usage)?.unwrap_or(20);
    let interval = match a
        .opt_value_from_str::<_, String>("--interval")
        .map_err(usage)?
    {
        Some(s) => time::parse_duration(&s)
            .filter(|d| !d.is_zero())
            .ok_or_else(|| usage(format!("--interval: not a duration: {s}")))?,
        None => Duration::from_secs(30),
    };
    let restore = !a.contains("--no-restore");
    let shutdown_save = !a.contains("--no-shutdown-save");
    let file = a.opt_value_from_str("--file").map_err(usage)?;
    let mut rules = if a.contains("--no-default-restart") {
        RestartRules::none()
    } else {
        RestartRules::default()
    };
    for r in a.values_from_str::<_, String>("--restart").map_err(usage)? {
        rules.add(&r);
    }
    let type_others = !a.contains("--no-type");
    let notify = a.opt_value_from_str("--notify").map_err(usage)?;
    let command: String = a
        .subcommand()
        .map_err(usage)?
        .ok_or_else(|| usage("a command is needed"))?;
    let import = if command == "import" {
        a.opt_free_from_str().map_err(usage)?
    } else {
        None
    };
    let rest = a.finish();
    if !rest.is_empty() {
        return Err(usage(format!(
            "unexpected: {}",
            rest.iter()
                .map(|s| s.to_string_lossy())
                .collect::<Vec<_>>()
                .join(" ")
        )));
    }
    Ok(Some(Cli {
        command,
        socket: Socket::resolve(name.as_deref(), path.as_deref()),
        dir,
        capture,
        keep,
        interval,
        restore,
        shutdown_save,
        file,
        rules,
        type_others,
        import,
        notify,
    }))
}

fn home() -> PathBuf {
    std::env::var_os("HOME").map_or_else(|| PathBuf::from("/"), PathBuf::from)
}

fn run(cli: Cli) -> Result<()> {
    let dir = match cli.dir.clone() {
        Some(d) => d,
        None => Store::default_dir(&cli.socket.name())
            .ok_or_else(|| Error::Other("neither XDG_DATA_HOME nor HOME is set".into()))?,
    };
    let home = home();
    let proc = Proc::default();
    let env = Env {
        proc: &proc,
        home: &home,
    };
    match cli.command.as_str() {
        "daemon" => {
            let store = Store::open(&dir)?;
            // Before the log: a second daemon (a config reload) must leave the first one's log alone.
            let Some(lock) = store.try_lock("daemon.lock")? else {
                let _ = writeln!(
                    std::io::stderr(),
                    "tmux-revive: a daemon already runs for {}",
                    cli.socket.path.display()
                );
                return Ok(());
            };
            if std::env::var_os("TMUX").is_some() && std::env::var_os(DETACHED).is_none() {
                drop(lock);
                return detach();
            }
            init_daemon_log(&dir)?;
            daemon::run(
                &store,
                &daemon::Config {
                    socket: cli.socket,
                    dir,
                    home,
                    interval: cli.interval,
                    debounce: Duration::from_secs(2),
                    keep: cli.keep,
                    capture: cli.capture,
                    restore: cli.restore,
                    shutdown_save: cli.shutdown_save,
                    rules: cli.rules,
                    type_others: cli.type_others,
                },
            )
        }
        "save" => save(&cli, &Store::open(&dir)?, &env),
        "restore" => restore_cmd(&cli, &Store::open(&dir)?, &env),
        "import" => import(cli, &Store::open(&dir)?),
        "list" => {
            list(&Store::open(&dir)?);
            Ok(())
        }
        other => Err(usage(format!("unknown command: {other}"))),
    }
}

fn save(cli: &Cli, store: &Store, env: &Env) -> Result<()> {
    let mut c = Control::connect(&cli.socket, None)?;
    let outcome = (|| {
        let taken = snapshot::take(&mut c, env, cli.capture)?;
        Ok(if taken.snapshot.is_empty() {
            "nothing to save: no session has more than an idle shell".to_owned()
        } else if let Some(p) = store.write(&taken, cli.keep)? {
            format!("saved {}", p.file_name().unwrap_or_default().display())
        } else {
            "unchanged since the last save".to_owned()
        })
    })();
    report(&mut c, cli.notify.as_deref(), outcome)
}

fn restore_cmd(cli: &Cli, store: &Store, env: &Env) -> Result<()> {
    let mut c = Control::connect(&cli.socket, None)?;
    let outcome = (|| {
        let (source, snap) = match &cli.file {
            Some(f) => (f.clone(), Store::load(f)?),
            None => daemon::newest(store, &cli.socket)?
                .ok_or_else(|| Error::Other(format!("no saves in {}", store.dir.display())))?,
        };
        let _lock = store.lock("restore.lock")?;
        let report = restore::restore(
            &mut c,
            &snap,
            &restore::Options {
                rules: &cli.rules,
                type_others: cli.type_others,
                store,
                env,
                prompt_timeout: Duration::from_secs(5),
            },
        )?;
        info!(from = %source.display(), panes = report.panes, "restored");
        Ok(
            match (report.restored.is_empty(), report.skipped.is_empty()) {
                (true, true) => "nothing to restore".to_owned(),
                (false, true) => format!("restored {}", report.restored.join(", ")),
                (true, false) => format!("already there: {}", report.skipped.join(", ")),
                (false, false) => format!(
                    "restored {}; already there: {}",
                    report.restored.join(", "),
                    report.skipped.join(", ")
                ),
            },
        )
    })();
    report(&mut c, cli.notify.as_deref(), outcome)
}

/// Logs what a command did, and with --notify also shows it on that client's status line.
fn report(c: &mut Control, notify: Option<&str>, outcome: Result<String>) -> Result<()> {
    if let Some(client) = notify {
        let msg = match &outcome {
            Ok(m) => format!("tmux-revive: {m}"),
            Err(e) => format!("tmux-revive: {e}"),
        };
        if let Err(e) = c.run(&format!(
            "display-message -c {} {}",
            tmux::quote(client),
            tmux::quote_format(&msg)
        )) {
            error!("showing the outcome in tmux: {e}");
        }
    }
    info!("{}", outcome?);
    Ok(())
}

fn import(cli: Cli, store: &Store) -> Result<()> {
    let path = cli
        .import
        .or_else(resurrect::default_last)
        .ok_or_else(|| Error::Other("no tmux-resurrect save found".into()))?;
    let snapshot = resurrect::load(&path).map_err(error::io(&path))?;
    let taken = snapshot::Taken {
        snapshot,
        contents: std::collections::BTreeMap::new(),
    };
    if let Some(p) = store.write(&taken, cli.keep)? {
        info!(
            panes = taken.snapshot.pane_count(),
            "imported {} as {}",
            path.display(),
            p.display()
        );
    } else {
        info!("{} is already the newest save", path.display());
    }
    Ok(())
}

fn list(store: &Store) {
    let last = store.last();
    let mut out = std::io::stdout().lock();
    for p in store.saves() {
        let summary = Store::load(&p).map_or_else(
            |e| format!("unreadable: {e}"),
            |s| format!("{} sessions, {} panes", s.sessions.len(), s.pane_count()),
        );
        let mark = if Some(&p) == last.as_ref() {
            " (last)"
        } else {
            ""
        };
        let _ = writeln!(out, "{}\t{summary}{mark}", p.display());
    }
}

/// The daemon runs from tmux's `run-shell -b`, whose output would end up in a pane: it logs to a
/// file in the save directory instead, started afresh each time.
/// Set in the daemon that [`detach`] starts.
const DETACHED: &str = "TMUX_REVIVE_DETACHED";

/// Starts the daemon again in a process group of its own, and returns. Started inside tmux (a
/// `run-shell` job, or a pane), the daemon would get the SIGTERM tmux sends its jobs when the
/// server exits, or the pane's SIGHUP; out of tmux's reach, it outlives the server and connects to
/// the next one.
fn detach() -> Result<()> {
    let exe = std::env::current_exe().map_err(|e| Error::Other(format!("own executable: {e}")))?;
    std::process::Command::new(&exe)
        .args(std::env::args_os().skip(1))
        .env(DETACHED, "1")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .process_group(0)
        .spawn()
        .map_err(error::io(&exe))?;
    Ok(())
}

fn init_daemon_log(dir: &std::path::Path) -> Result<()> {
    std::fs::create_dir_all(dir).map_err(error::io(dir))?;
    let path = dir.join("daemon.log");
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&path)
        .map_err(error::io(&path))?;
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter())
        .with_ansi(false)
        .with_writer(std::sync::Mutex::new(file))
        .try_init();
    Ok(())
}

fn filter() -> tracing_subscriber::EnvFilter {
    tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"))
}

fn main() -> ExitCode {
    let cli = match parse(std::env::args_os().skip(1).collect()) {
        Ok(Some(cli)) => cli,
        Ok(None) => return ExitCode::SUCCESS,
        Err(e) => {
            let _ = writeln!(std::io::stderr(), "tmux-revive: {e}");
            return ExitCode::from(2);
        }
    };
    if cli.command != "daemon" {
        let _ = tracing_subscriber::fmt()
            .with_env_filter(filter())
            .with_writer(std::io::stderr)
            .without_time()
            .with_target(false)
            .try_init();
    }
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            error!("{e}");
            ExitCode::FAILURE
        }
    }
}
