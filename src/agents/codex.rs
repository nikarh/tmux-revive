//! Codex CLI (<https://github.com/openai/codex>).
//!
//! Reopens the exact conversation. While it runs, Codex's native process keeps the conversation's
//! rollout file open: `~/.codex/sessions/YYYY/MM/DD/rollout-<time>-<id>.jsonl`. Before anything is
//! typed there's no such file yet, and the pane starts a fresh codex.

use std::path::{Path, PathBuf};

use super::flags::{FlagSpec, first_word, flag_value, keep_flags};
use super::{Agent, Env, find_uuid, first_line, strings};
use crate::procfs::mtime;

const SPEC: FlagSpec = FlagSpec {
    value: &[
        "-c",
        "--config",
        "--enable",
        "--disable",
        "--remote",
        "--remote-auth-token-env",
        "-m",
        "--model",
        "--local-provider",
        "-p",
        "--profile",
        "-s",
        "--sandbox",
        "-C",
        "--cd",
        "--add-dir",
        "-a",
        "--ask-for-approval",
    ],
    variadic: &["-i", "--image"],
    optional: &[],
    drop: &[
        "--last",
        "--all",
        "--include-non-interactive",
        "-i",
        "--image",
    ],
};

/// Subcommands other than resume and fork aren't the interactive TUI.
const SUBCOMMANDS: &[&str] = &[
    "exec",
    "e",
    "review",
    "login",
    "logout",
    "mcp",
    "plugin",
    "mcp-server",
    "app-server",
    "remote-control",
    "app",
    "completion",
    "update",
    "doctor",
    "sandbox",
    "debug",
    "execpolicy",
    "apply",
    "a",
    "cloud",
    "cloud-tasks",
    "responses-api-proxy",
    "stdio-to-uds",
    "exec-server",
    "features",
    "help",
];

pub struct Codex;

impl Codex {
    /// The process that owns the conversation: the native codex binary. npm installs start it from
    /// a node wrapper, so look one level down too.
    fn native(env: &Env, pid: i32) -> Option<i32> {
        if env.proc.comm(pid).as_deref() == Some("codex") {
            return Some(pid);
        }
        env.proc
            .children(pid)
            .into_iter()
            .find(|&c| env.proc.comm(c).as_deref() == Some("codex"))
    }

    /// Your own conversations only: not sub-agents, not `codex exec`.
    fn is_users(path: &Path) -> bool {
        let Some(line) = first_line(path) else {
            return false;
        };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) else {
            return false;
        };
        let payload = v.get("payload");
        let source = payload
            .and_then(|p| p.get("source"))
            .and_then(|s| s.as_str());
        let thread = payload
            .and_then(|p| p.get("thread_source"))
            .and_then(|s| s.as_str())
            .unwrap_or("user");
        matches!(source, Some("cli" | "vscode")) && thread == "user"
    }
}

impl Agent for Codex {
    fn name(&self) -> &'static str {
        "codex"
    }

    fn exact(&self) -> bool {
        true
    }

    fn matches(&self, env: &Env, pid: i32) -> bool {
        if env.proc.comm(pid).as_deref() != Some("codex")
            && env.proc.name(pid).as_deref() != Some("codex")
        {
            return false;
        }
        let Some(args) = env.proc.args(pid) else {
            return false;
        };
        !first_word(&SPEC, &args).is_some_and(|w| SUBCOMMANDS.contains(&w))
    }

    /// The path of the rollout file (the newest, if a /new or /fork left several open).
    fn session(&self, env: &Env, pid: i32) -> Option<String> {
        let native = Self::native(env, pid)?;
        env.proc
            .open_files(native)
            .into_iter()
            .filter_map(|f| {
                let s = f.to_string_lossy();
                let s = s.strip_suffix(" (deleted)").unwrap_or(&s).to_owned();
                let name = Path::new(&s).file_name()?.to_string_lossy().into_owned();
                let is_rollout = s.contains("/sessions/")
                    && name.starts_with("rollout-")
                    && Path::new(&name)
                        .extension()
                        .is_some_and(|e| e.eq_ignore_ascii_case("jsonl"));
                let path = PathBuf::from(&s);
                (is_rollout && path.is_file() && Self::is_users(&path))
                    .then(|| Some((mtime(&path)?, s)))?
            })
            .max_by_key(|(m, _)| *m)
            .map(|(_, s)| s)
    }

    fn resume(&self, env: &Env, pid: i32, rollout: &str) -> Option<Vec<String>> {
        let name = Path::new(rollout)
            .file_name()?
            .to_string_lossy()
            .into_owned();
        let id = find_uuid(&name)?.to_owned();
        let args = env.proc.args(pid)?;
        let mut argv = strings(&["codex", "resume", &id]);
        // Started from another directory, codex would ask which one to use; -C answers.
        if flag_value(&["-C", "--cd"], &args).is_none()
            && let Some(cwd) = first_line(Path::new(rollout))
                .and_then(|l| serde_json::from_str::<serde_json::Value>(&l).ok())
                .and_then(|v| Some(v.get("payload")?.get("cwd")?.as_str()?.to_owned()))
        {
            argv.extend(["-C".to_owned(), cwd]);
        }
        argv.extend(keep_flags(&SPEC, &args));
        Some(argv)
    }

    /// No conversation yet (nothing typed): start a fresh one with the same flags.
    fn continue_latest(&self, env: &Env, pid: i32) -> Option<Vec<String>> {
        let mut argv = strings(&["codex"]);
        argv.extend(keep_flags(&SPEC, &env.proc.args(pid)?));
        Some(argv)
    }
}
