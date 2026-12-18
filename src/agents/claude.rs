//! Claude Code (<https://claude.com/claude-code>).
//!
//! Reopens the exact conversation. Claude Code registers each running session in
//! `~/.claude/sessions/<pid>.json` together with the process start time, so a recycled pid can't
//! match, and the entry follows `/clear`: the pane gets the conversation it was actually in.

use std::fs;
use std::path::PathBuf;

use super::flags::{FlagSpec, keep_flags};
use super::{Agent, Env, strings};

/// Flags that take a value (`claude --help`, v2.1.316), so a value isn't mistaken for the prompt.
const SPEC: FlagSpec = FlagSpec {
    value: &[
        "--agent",
        "--agents",
        "--append-system-prompt",
        "--autocompact",
        "--debug-file",
        "--effort",
        "--environment",
        "--fallback-model",
        "--input-format",
        "--json-schema",
        "--max-budget-usd",
        "--model",
        "-n",
        "--name",
        "--output-format",
        "--permission-mode",
        "--permission-prompts",
        "--plugin-dir",
        "--plugin-url",
        "--remote-control-session-name-prefix",
        "--session-id",
        "--setting-sources",
        "--settings",
        "--system-prompt",
        "--system-prompt-snapshot",
    ],
    variadic: &[
        "--add-dir",
        "--allowedTools",
        "--allowed-tools",
        "--betas",
        "--disallowedTools",
        "--disallowed-tools",
        "--file",
        "--mcp-config",
        "--tools",
    ],
    optional: &[
        "--cloud",
        "-d",
        "--debug",
        "--from-pr",
        "--prompt-suggestions",
        "--remote-control",
        "-r",
        "--resume",
        "--teleport",
        "-w",
        "--worktree",
    ],
    // Flags that pick or start a conversation; replaced by --resume <id>.
    drop: &[
        "-c",
        "--continue",
        "-r",
        "--resume",
        "--session-id",
        "--fork-session",
        "--from-pr",
        "--teleport",
    ],
};

/// Subcommands (`claude --help`, v2.1.325): not conversations, saved like any other command.
const SUBCOMMANDS: &[&str] = &[
    "agents",
    "attach",
    "auth",
    "auto-mode",
    "doctor",
    "gateway",
    "import",
    "install",
    "logs",
    "mcp",
    "plugin",
    "plugins",
    "purge",
    "respawn",
    "rm",
    "setup-token",
    "stop",
    "kill",
    "ultrareview",
    "update",
    "upgrade",
];

pub struct Claude;

impl Claude {
    fn dir(env: &Env, pid: i32) -> PathBuf {
        env.agent_dir(pid, "CLAUDE_CONFIG_DIR", ".claude")
    }
}

impl Agent for Claude {
    fn name(&self) -> &'static str {
        "claude"
    }

    fn exact(&self) -> bool {
        true
    }

    fn matches(&self, env: &Env, pid: i32) -> bool {
        if env.proc.comm(pid).as_deref() != Some("claude") {
            return false;
        }
        let Some(args) = env.proc.args(pid) else {
            return false;
        };
        // Remote Control (rc) isn't a conversation either, but comes back as it was: restart().
        !args
            .first()
            .is_some_and(|a| SUBCOMMANDS.contains(&a.as_str()))
    }

    /// Remote Control (`claude rc`, `claude remote-control`) has no conversation of its own: start
    /// it again with the same arguments.
    fn restart(&self, env: &Env, pid: i32) -> Option<Vec<String>> {
        let args = env.proc.args(pid)?;
        if !matches!(
            args.first().map(String::as_str),
            Some("rc" | "remote-control")
        ) {
            return None;
        }
        let mut argv = strings(&["claude"]);
        argv.extend(args);
        Some(argv)
    }

    fn session(&self, env: &Env, pid: i32) -> Option<String> {
        let path = Self::dir(env, pid)
            .join("sessions")
            .join(format!("{pid}.json"));
        let v: serde_json::Value = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
        if v.get("kind")?.as_str()? != "interactive" {
            return None;
        }
        let id = v.get("sessionId")?.as_str()?;
        // procStart is the process's start in clock ticks: a recycled pid doesn't match.
        let start = v.get("procStart").and_then(|s| match s {
            serde_json::Value::String(s) => s.parse::<u64>().ok(),
            serde_json::Value::Number(n) => n.as_u64(),
            _ => None,
        })?;
        (env.proc.stat(pid)?.start == start && !id.is_empty()).then(|| id.to_owned())
    }

    fn resume(&self, env: &Env, pid: i32, id: &str) -> Option<Vec<String>> {
        // Before anything is typed there's no transcript to resume: start a session with that id.
        let projects = Self::dir(env, pid).join("projects");
        let transcript = format!("{id}.jsonl");
        let typed = fs::read_dir(projects)
            .into_iter()
            .flatten()
            .flatten()
            .any(|p| p.path().join(&transcript).is_file());
        let flag = if typed { "--resume" } else { "--session-id" };
        let mut argv = strings(&["claude", flag, id]);
        argv.extend(keep_flags(&SPEC, &env.proc.args(pid)?));
        Some(argv)
    }

    fn continue_latest(&self, env: &Env, pid: i32) -> Option<Vec<String>> {
        let mut argv = strings(&["claude", "--continue"]);
        argv.extend(keep_flags(&SPEC, &env.proc.args(pid)?));
        Some(argv)
    }
}
