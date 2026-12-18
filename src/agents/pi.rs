//! pi (<https://github.com/badlogic/pi-mono>).
//!
//! pi writes one JSONL file per session under `~/.pi/agent/sessions/--<directory>--/` and doesn't
//! record which process has which one open. This picks the file for the process's directory that
//! was written most recently since the process started, and only when no other pi works in that
//! directory. pi hides its own command line, so its flags can't be kept.

use std::fs;
use std::path::PathBuf;

use super::{Agent, Env, strings};
use crate::procfs::{basename, epoch_secs, mtime};

pub struct Pi;

impl Agent for Pi {
    fn name(&self) -> &'static str {
        "pi"
    }

    fn matches(&self, env: &Env, pid: i32) -> bool {
        // pi renames its process to "pi".
        if env.proc.comm(pid).as_deref() != Some("pi")
            && env.proc.name(pid).as_deref() != Some("pi")
        {
            return false;
        }
        // Not Debian's /usr/bin/pi, which prints digits of pi: the agent runs on node (or bun).
        env.proc.exe(pid).is_none_or(|exe| {
            let exe = exe.to_string_lossy();
            let exe = basename(&exe);
            exe.starts_with("node") || exe.starts_with("bun")
        })
    }

    fn session(&self, env: &Env, pid: i32) -> Option<String> {
        if !env.proc.alone_in_cwd(pid, None) {
            return None;
        }
        let cwd = env.proc.cwd(pid)?;
        let since = env.proc.start_epoch(pid)?;
        let dir = env
            .proc
            .env(pid, "PI_CODING_AGENT_DIR")
            .filter(|d| !d.is_empty())
            .map_or_else(
                || env.home.join(".pi/agent"),
                |d| match d.strip_prefix("~/") {
                    Some(rest) => env.home.join(rest),
                    None => PathBuf::from(d),
                },
            );
        let cwd = cwd.to_string_lossy();
        let enc: String = cwd
            .strip_prefix('/')
            .unwrap_or(&cwd)
            .chars()
            .map(|c| {
                if matches!(c, '/' | '\\' | ':') {
                    '-'
                } else {
                    c
                }
            })
            .collect();
        fs::read_dir(dir.join("sessions").join(format!("--{enc}--")))
            .ok()?
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e == "jsonl") && p.is_file())
            .filter_map(|p| Some((epoch_secs(mtime(&p)?), p)))
            .filter(|(m, _)| *m >= since)
            .max_by_key(|(m, _)| *m)
            .map(|(_, p)| p.to_string_lossy().into_owned())
    }

    fn resume(&self, _env: &Env, _pid: i32, file: &str) -> Option<Vec<String>> {
        Some(strings(&["pi", "--session", file]))
    }

    fn continue_latest(&self, _env: &Env, _pid: i32) -> Option<Vec<String>> {
        Some(strings(&["pi", "-c"]))
    }
}
