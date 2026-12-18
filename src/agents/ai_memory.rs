//! ai-memory (<https://github.com/akitaonrails/ai-memory>).
//!
//! `ai-memory run <harness>` launches a coding agent as a child process and keeps ai-memory's own
//! hooks and MCP in the loop. The harness's conversation is found by that harness's own adapter
//! and reopened through ai-memory again, so a restored pane keeps the wrapper.

use super::{AGENTS, Agent, Env, strings};

pub struct AiMemory;

impl AiMemory {
    /// The adapter and pid of the harness it launched.
    fn harness(env: &Env, pid: i32) -> Option<(&'static dyn Agent, i32)> {
        env.proc.children(pid).into_iter().find_map(|child| {
            AGENTS
                .iter()
                .find(|a| a.name() != "ai-memory" && a.matches(env, child))
                .map(|a| (*a, child))
        })
    }

    /// `ai-memory run <harness> <the harness command without its program>`.
    fn wrap(harness: &dyn Agent, cmd: Vec<String>) -> Vec<String> {
        let mut argv = strings(&["ai-memory", "run", harness.name()]);
        argv.extend(cmd.into_iter().skip(1));
        argv
    }
}

impl Agent for AiMemory {
    fn name(&self) -> &'static str {
        "ai-memory"
    }

    fn matches(&self, env: &Env, pid: i32) -> bool {
        (env.proc.comm(pid).as_deref() == Some("ai-memory")
            || env.proc.name(pid).as_deref() == Some("ai-memory"))
            && env
                .proc
                .args(pid)
                .is_some_and(|a| a.first().is_some_and(|w| w == "run"))
    }

    fn session(&self, env: &Env, pid: i32) -> Option<String> {
        let (harness, child) = Self::harness(env, pid)?;
        harness.session(env, child)
    }

    fn resume(&self, env: &Env, pid: i32, id: &str) -> Option<Vec<String>> {
        let (harness, child) = Self::harness(env, pid)?;
        Some(Self::wrap(harness, harness.resume(env, child, id)?))
    }

    fn continue_latest(&self, env: &Env, pid: i32) -> Option<Vec<String>> {
        let (harness, child) = Self::harness(env, pid)?;
        Some(Self::wrap(harness, harness.continue_latest(env, child)?))
    }
}
