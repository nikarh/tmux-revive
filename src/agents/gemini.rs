//! Gemini CLI (<https://github.com/google-gemini/gemini-cli>).
//!
//! Gemini writes one JSONL file per session under `~/.gemini/tmp/<project>/chats/` and doesn't
//! record which process has which one open. This picks the newest session of the process's
//! project that started after the process did and that you've typed in, and only when no other
//! gemini works in that directory. Otherwise it uses the session the process was started with
//! (`--resume` or `--session-id`). A session nobody typed in starts fresh.

use std::fs;
use std::path::Path;

use super::flags::{FlagSpec, first_word, flag_value, keep_flags};
use super::{Agent, Env, first_line, is_uuid, strings};
use crate::time::parse_iso8601;

const SPEC: FlagSpec = FlagSpec {
    value: &[
        "-m",
        "--model",
        "-p",
        "--prompt",
        "-i",
        "--prompt-interactive",
        "--approval-mode",
        "-o",
        "--output-format",
        "--session-file",
        "--session-id",
        "--policy",
        "--admin-policy",
        "--allowed-mcp-server-names",
        "--allowed-tools",
        "-e",
        "--extensions",
        "--include-directories",
    ],
    variadic: &[],
    optional: &["-r", "--resume", "-w", "--worktree", "--delete-session"],
    drop: &[
        "-r",
        "--resume",
        "--session-id",
        "--session-file",
        "-i",
        "--prompt-interactive",
        "-w",
        "--worktree",
        "--list-sessions",
        "--delete-session",
        "-l",
        "--list-extensions",
    ],
};

/// The id of the "environment context" message Gemini writes into every new session.
const ENV_CONTEXT: &str = "d04923d38bb0f6017037e74183378ef4";

const SUBCOMMANDS: &[&str] = &[
    "mcp",
    "extensions",
    "extension",
    "skills",
    "skill",
    "hooks",
    "hook",
    "gemma",
];

/// Headless runs (-p), ACP, listings and the sandbox aren't the interactive TUI.
const NOT_TUI: &[&str] = &[
    "-p",
    "--prompt",
    "--acp",
    "--experimental-acp",
    "-l",
    "--list-extensions",
    "--list-sessions",
    "--delete-session",
    "-v",
    "--version",
    "-h",
    "--help",
    "-s",
    "--sandbox",
];

pub struct Gemini;

impl Gemini {
    /// Gemini relaunches itself as a child node process; that one is the interactive session.
    fn tui(env: &Env, pid: i32) -> i32 {
        env.proc
            .children(pid)
            .into_iter()
            .find(|&c| env.proc.name(c).as_deref() == Some("gemini"))
            .unwrap_or(pid)
    }

    fn typed_in(path: &Path) -> bool {
        fs::read_to_string(path).is_ok_and(|s| {
            s.lines()
                .any(|l| l.contains("\"type\":\"user\"") && !l.contains(ENV_CONTEXT))
        })
    }

    fn newest_session(env: &Env, tui: i32) -> Option<String> {
        if !env.proc.alone_in_cwd(tui, None) {
            return None;
        }
        let cwd = env.proc.cwd(tui)?;
        let since = env.proc.start_epoch(tui)?;
        let home = env.agent_dir(tui, "GEMINI_CLI_HOME", "").join(".gemini");
        let projects: serde_json::Value =
            serde_json::from_slice(&fs::read(home.join("projects.json")).ok()?).ok()?;
        let slug = projects
            .get("projects")?
            .get(cwd.to_str()?)?
            .as_str()?
            .to_owned();
        let mut best: Option<(u64, String)> = None;
        for entry in fs::read_dir(home.join("tmp").join(slug).join("chats")).ok()? {
            let path = entry.ok()?.path();
            let name = path.file_name()?.to_string_lossy().into_owned();
            if !(name.starts_with("session-")
                && path
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("jsonl")))
            {
                continue;
            }
            let Some(head) =
                first_line(&path).and_then(|l| serde_json::from_str::<serde_json::Value>(&l).ok())
            else {
                continue;
            };
            let Some(start) = head
                .get("startTime")
                .and_then(|v| v.as_str())
                .and_then(parse_iso8601)
            else {
                continue;
            };
            if start >= since
                && best.as_ref().is_none_or(|(b, _)| start > *b)
                && Self::typed_in(&path)
                && let Some(id) = head.get("sessionId").and_then(|v| v.as_str())
            {
                best = Some((start, id.to_owned()));
            }
        }
        best.map(|(_, id)| id)
    }
}

impl Agent for Gemini {
    fn name(&self) -> &'static str {
        "gemini"
    }

    fn matches(&self, env: &Env, pid: i32) -> bool {
        if env.proc.name(pid).as_deref() != Some("gemini") {
            return false;
        }
        let Some(args) = env.proc.args(pid) else {
            return false;
        };
        if first_word(&SPEC, &args).is_some_and(|w| SUBCOMMANDS.contains(&w)) {
            return false;
        }
        !args
            .iter()
            .any(|a| NOT_TUI.contains(&a.as_str()) || a.starts_with("--prompt="))
    }

    fn session(&self, env: &Env, pid: i32) -> Option<String> {
        let tui = Self::tui(env, pid);
        if let Some(id) = Self::newest_session(env, tui) {
            return Some(id);
        }
        let args = env.proc.args(pid)?;
        flag_value(&["-r", "--resume", "--session-id"], &args)
            .filter(|v| is_uuid(v))
            .map(str::to_owned)
    }

    fn resume(&self, env: &Env, pid: i32, id: &str) -> Option<Vec<String>> {
        let mut argv = strings(&["gemini", "--resume", id]);
        argv.extend(keep_flags(&SPEC, &env.proc.args(pid)?));
        Some(argv)
    }

    /// Nothing typed yet: start a fresh session with the same flags.
    fn continue_latest(&self, env: &Env, pid: i32) -> Option<Vec<String>> {
        let mut argv = strings(&["gemini"]);
        argv.extend(keep_flags(&SPEC, &env.proc.args(pid)?));
        Some(argv)
    }
}
