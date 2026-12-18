//! opencode (<https://opencode.ai>).
//!
//! opencode keeps sessions in a SQLite database and doesn't record which process has which one
//! open. This picks the newest top-level session in the process's directory that was updated after
//! the process started, and only when no other opencode works in that directory. Before anything
//! is written, it uses the session the process was started with (`-s`), if any.

use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags};

use super::flags::{FlagSpec, first_word, flag_value, keep_flags};
use super::{Agent, Env, strings};

const SPEC: FlagSpec = FlagSpec {
    value: &[
        "-m",
        "--model",
        "-s",
        "--session",
        "--prompt",
        "--agent",
        "--port",
        "--hostname",
        "--mdns-domain",
        "--log-level",
        "--replay-limit",
        "--server",
    ],
    variadic: &["--cors"],
    optional: &[],
    drop: &["-c", "--continue", "-s", "--session", "--fork", "--prompt"],
};

/// Subcommands aren't the interactive TUI, except 2.x's `mini`. Any other positional word is the
/// project directory.
const SUBCOMMANDS: &[&str] = &[
    "acp",
    "mcp",
    "attach",
    "run",
    "debug",
    "providers",
    "auth",
    "agent",
    "upgrade",
    "update",
    "uninstall",
    "serve",
    "web",
    "models",
    "stats",
    "export",
    "import",
    "github",
    "pr",
    "session",
    "plugin",
    "plug",
    "db",
    "completion",
    "api",
    "service",
    "reload",
    "pair",
];

pub struct Opencode;

impl Opencode {
    /// `opencode`, or `opencode mini` for 2.x's minimal interface.
    fn program(args: &[String]) -> Vec<String> {
        if first_word(&SPEC, args) == Some("mini") {
            strings(&["opencode", "mini"])
        } else {
            strings(&["opencode"])
        }
    }

    fn db(env: &Env, pid: i32) -> Option<PathBuf> {
        let data = env
            .agent_dir(pid, "XDG_DATA_HOME", ".local/share")
            .join("opencode");
        let db = match env
            .proc
            .env(pid, "OPENCODE_DB")
            .unwrap_or_default()
            .as_str()
        {
            "" => data.join("opencode.db"),
            ":memory:" => return None,
            p if p.starts_with('/') => PathBuf::from(p),
            p => data.join(p),
        };
        db.is_file().then_some(db)
    }

    fn newest_session(env: &Env, pid: i32) -> Option<String> {
        let only_tui = |p: i32| Opencode.matches(env, p);
        if !env.proc.alone_in_cwd(pid, Some(&only_tui)) {
            return None;
        }
        let db = Self::db(env, pid)?;
        let cwd = env.proc.cwd(pid)?;
        let since = i64::try_from(env.proc.start_epoch(pid)?).ok()?;
        let mut databases = env.opencode.borrow_mut();
        let database = databases
            .entry(db)
            .or_insert_with_key(|path| Database::open(path));
        database
            .as_ref()?
            .newest(cwd.to_str()?, since.saturating_mul(1000))
    }
}

pub(super) struct Database {
    conn: Connection,
    queries: Vec<String>,
}

impl Database {
    fn open(path: &Path) -> Option<Self> {
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .ok()?;
        conn.busy_timeout(Duration::from_secs(2)).ok()?;
        // A database can have both tables. Prefer 2.x, falling back to older sessions.
        let queries = ["session_v2", "session"]
            .into_iter()
            .filter(|table| conn.table_exists(None, *table).unwrap_or(false))
            .map(|table| {
                format!(
                    "SELECT id FROM {table} WHERE parent_id IS NULL AND directory = ?1 \
                     AND time_updated >= ?2 ORDER BY time_updated DESC LIMIT 1"
                )
            })
            .collect();
        Some(Self { conn, queries })
    }

    fn newest(&self, cwd: &str, since_ms: i64) -> Option<String> {
        self.queries.iter().find_map(|query| {
            self.conn
                .query_row(query, (cwd, since_ms), |row| row.get::<_, String>(0))
                .ok()
                .filter(|id| id.starts_with("ses_"))
        })
    }
}

impl Agent for Opencode {
    fn name(&self) -> &'static str {
        "opencode"
    }

    fn matches(&self, env: &Env, pid: i32) -> bool {
        // opencode 2.x ships the native binary as opencode.exe.
        if !matches!(
            env.proc.comm(pid).as_deref(),
            Some("opencode" | "opencode.exe")
        ) {
            return false;
        }
        let Some(args) = env.proc.args(pid) else {
            return false;
        };
        !first_word(&SPEC, &args).is_some_and(|w| SUBCOMMANDS.contains(&w))
    }

    fn session(&self, env: &Env, pid: i32) -> Option<String> {
        Self::newest_session(env, pid).or_else(|| {
            let args = env.proc.args(pid)?;
            flag_value(&["-s", "--session"], &args)
                .filter(|id| id.starts_with("ses_"))
                .map(str::to_owned)
        })
    }

    fn resume(&self, env: &Env, pid: i32, id: &str) -> Option<Vec<String>> {
        let args = env.proc.args(pid)?;
        let mut argv = Self::program(&args);
        argv.extend(["-s".to_owned(), id.to_owned()]);
        argv.extend(keep_flags(&SPEC, &args));
        Some(argv)
    }

    fn continue_latest(&self, env: &Env, pid: i32) -> Option<Vec<String>> {
        let args = env.proc.args(pid)?;
        let mut argv = Self::program(&args);
        argv.push("-c".to_owned());
        argv.extend(keep_flags(&SPEC, &args));
        Some(argv)
    }
}
