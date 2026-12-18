//! Coding agents whose panes come back on the conversation they were in.
//!
//! Each adapter recognizes the agent's process, finds the conversation that process has open from
//! the agent's own files, and builds the command that reopens it with the same flags. Ported from
//! tmux-restore's `agents/*.sh` (MIT, see NOTICE).

mod ai_memory;
mod claude;
mod codex;
pub mod flags;
mod gemini;
mod opencode;
mod pi;

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::procfs::Proc;

/// Shared by the panes of one snapshot. Dropping it closes the opencode databases.
pub struct Env<'a> {
    pub proc: Proc,
    /// The user's home, for the agents' default data directories.
    pub home: &'a Path,
    opencode: RefCell<HashMap<PathBuf, Option<opencode::Database>>>,
}

impl<'a> Env<'a> {
    pub fn new(home: &'a Path) -> Self {
        Self {
            proc: Proc::default(),
            home,
            opencode: RefCell::default(),
        }
    }

    /// A directory an agent keeps its data in: `$var` as the process sees it, else `~/<default>`.
    pub fn agent_dir(&self, pid: i32, var: &str, default: &str) -> PathBuf {
        self.proc
            .env(pid, var)
            .filter(|v| !v.is_empty())
            .map_or_else(|| self.home.join(default), PathBuf::from)
    }
}

pub trait Agent: Sync {
    fn name(&self) -> &'static str;
    /// The adapter knows which conversation each process has open, so two panes that resume the
    /// same id really show the same conversation. A heuristic one can collide.
    fn exact(&self) -> bool {
        false
    }
    fn matches(&self, env: &Env, pid: i32) -> bool;
    /// Not a conversation, but something to start again as it was.
    fn restart(&self, _env: &Env, _pid: i32) -> Option<Vec<String>> {
        None
    }
    /// The id of the conversation the process has open.
    fn session(&self, env: &Env, pid: i32) -> Option<String>;
    /// The command that reopens conversation `id`.
    fn resume(&self, env: &Env, pid: i32, id: &str) -> Option<Vec<String>>;
    /// The command that continues the latest conversation in the directory (no id found).
    fn continue_latest(&self, _env: &Env, _pid: i32) -> Option<Vec<String>> {
        None
    }
}

pub static AGENTS: &[&dyn Agent] = &[
    &ai_memory::AiMemory,
    &claude::Claude,
    &codex::Codex,
    &gemini::Gemini,
    &opencode::Opencode,
    &pi::Pi,
];

/// An agent found in a pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub agent: &'static str,
    /// The command that brings it back, if one was worked out.
    pub argv: Option<Vec<String>>,
    /// What the command reopens, when that was decided by a heuristic: two panes with the same key
    /// would show one conversation twice, so neither is resumed.
    pub key: Option<String>,
}

/// Looks for an agent in process `pid` (a pane's foreground process).
pub fn detect(env: &Env, pid: i32) -> Option<Found> {
    let agent = AGENTS.iter().find(|a| a.matches(env, pid))?;
    Some(reopen(*agent, env, pid))
}

fn reopen(agent: &dyn Agent, env: &Env, pid: i32) -> Found {
    let name = agent.name();
    let with_scope = |argv: Vec<String>| {
        let mut out = scope_prefix(&env.proc, pid);
        out.extend(argv);
        out
    };
    if let Some(argv) = agent.restart(env, pid) {
        return Found {
            agent: name,
            argv: Some(with_scope(argv)),
            key: None,
        };
    }
    if let Some(id) = agent.session(env, pid)
        && let Some(argv) = agent.resume(env, pid, &id)
    {
        return Found {
            agent: name,
            argv: Some(with_scope(argv)),
            key: (!agent.exact()).then(|| format!("{name}:{id}")),
        };
    }
    if let Some(argv) = agent.continue_latest(env, pid) {
        let cwd = env.proc.cwd(pid).unwrap_or_default();
        return Found {
            agent: name,
            argv: Some(with_scope(argv)),
            key: Some(format!("{name}:latest:{}", cwd.display())),
        };
    }
    Found {
        agent: name,
        argv: None,
        key: None,
    }
}

/// `systemd-run --user --scope -q -p MemoryMax=N` when the process runs in a memory-capped scope
/// of its own (started with `systemd-run --user --scope -p MemoryMax=8G claude`), so that the
/// restored agent gets the same cap.
fn scope_prefix(proc: &Proc, pid: i32) -> Vec<String> {
    let Some(cgroup) = proc.cgroup(pid) else {
        return Vec::new();
    };
    let Some(scope) = cgroup.rsplit('/').next() else {
        return Vec::new();
    };
    // A transient scope of its own, as `systemd-run --scope` makes them: run-<id>.scope.
    if scope
        .strip_prefix("run-")
        .and_then(|s| s.strip_suffix(".scope"))
        .is_none()
    {
        return Vec::new();
    }
    let max =
        std::fs::read_to_string(format!("/sys/fs/cgroup{cgroup}/memory.max")).unwrap_or_default();
    let max = max.trim();
    if max.is_empty() || max == "max" {
        return Vec::new();
    }
    ["systemd-run", "--user", "--scope", "-q", "-p"]
        .iter()
        .map(|&s| s.to_owned())
        .chain([format!("MemoryMax={max}")])
        .collect()
}

/// The text of a UUID somewhere in `s` (the last one).
fn find_uuid(s: &str) -> Option<&str> {
    let b = s.as_bytes();
    (0..b.len().saturating_sub(35))
        .rev()
        .filter_map(|i| s.get(i..i + 36))
        .find(|c| is_uuid(c))
}

fn is_uuid(s: &str) -> bool {
    s.len() == 36
        && s.char_indices().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => c == '-',
            _ => c.is_ascii_digit() || ('a'..='f').contains(&c),
        })
}

fn strings(v: &[&str]) -> Vec<String> {
    v.iter().map(|&s| s.to_owned()).collect()
}

/// The first record of a JSON Lines file.
fn first_record(path: &Path) -> Option<serde_json::Value> {
    use std::io::BufRead;
    let f = std::fs::File::open(path).ok()?;
    let mut line = Vec::new();
    std::io::BufReader::new(f)
        .read_until(b'\n', &mut line)
        .ok()?;
    serde_json::from_slice(&line).ok()
}

#[cfg(test)]
mod tests;
