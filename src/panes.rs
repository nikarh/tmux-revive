//! What runs in a pane, and what a restore does with it.

use std::collections::HashMap;

use crate::agents::{self, Env, Found};
use crate::procfs::basename;

/// Shells: a pane whose foreground process is its shell is idle.
const SHELLS: &[&str] = &[
    "sh", "bash", "zsh", "fish", "dash", "ksh", "mksh", "oksh", "tcsh", "csh", "nu", "elvish",
    "xonsh", "yash",
];

pub fn is_shell(argv0: &str) -> bool {
    SHELLS.contains(&basename(argv0).trim_start_matches('-'))
}

/// An interactive shell: a shell given only flags (`bash`, `-zsh`, `bash --norc`), not a script
/// or `-c` command. One running inside the pane's shell (or started by `default-command`) leaves
/// the pane as idle as the shell itself.
fn is_interactive_shell(argv: &[String]) -> bool {
    argv.split_first().is_some_and(|(first, rest)| {
        is_shell(first) && rest.iter().all(|a| a.starts_with('-') && a != "-c")
    })
}

/// A pane's foreground program, as found at save time.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Inspected {
    /// The foreground process's command line; none when the shell is idle.
    pub command: Option<Vec<String>>,
    /// The coding agent running there, if any.
    pub found: Option<Found>,
}

/// Looks at the process running in a pane. The shell's terminal knows its foreground process group
/// (`tpgid` in `/proc/<pane pid>/stat`); that group's leader is what the user started there.
pub fn inspect(env: &Env, pane_pid: i32) -> Inspected {
    let Some(stat) = env.proc.stat(pane_pid) else {
        return Inspected::default();
    };
    let fg = if stat.tpgid > 0 && stat.tpgid != pane_pid {
        stat.tpgid
    } else {
        // A pane created a moment ago: tmux's child hasn't started the shell yet.
        if env
            .proc
            .comm(pane_pid)
            .is_some_and(|c| c.starts_with("tmux"))
        {
            return Inspected::default();
        }
        // The shell itself is in the foreground (idle), or the pane runs a program directly.
        let argv0 = env.proc.argv(pane_pid);
        if argv0
            .as_ref()
            .and_then(|a| a.first())
            .is_none_or(|a| is_shell(a))
        {
            return Inspected::default();
        }
        pane_pid
    };
    let command = env.proc.argv(fg);
    if command.as_deref().is_some_and(is_interactive_shell) {
        return Inspected::default();
    }
    Inspected {
        command,
        found: agents::detect(env, fg),
    }
}

/// Two panes that would reopen the same conversation by a guess (or "the latest" in the same
/// directory) would show it twice and lose the other: neither is resumed.
pub fn drop_collisions(panes: &mut [Inspected]) {
    let mut count: HashMap<String, usize> = HashMap::new();
    for key in panes.iter().filter_map(|p| p.found.as_ref()?.key.clone()) {
        *count.entry(key).or_default() += 1;
    }
    for p in panes.iter_mut() {
        if let Some(found) = &mut p.found
            && found.key.as_ref().is_some_and(|k| count.get(k) > Some(&1))
        {
            found.argv = None;
        }
    }
}

/// Which programs are started again on restore (the rest is typed on the prompt).
#[derive(Debug, Clone)]
pub struct RestartRules {
    /// Command prefixes, by words: `git log` matches `git log --oneline`; the program is compared
    /// by its name, so `nvim` matches `/usr/bin/nvim`.
    pub prefixes: Vec<Vec<String>>,
    /// Monitors and log followers (`journalctl -f`, `kubectl logs -f`, ...).
    pub followers: bool,
}

/// Programs that are safe to start again: tmux-resurrect's defaults and the monitors tmux-restore
/// added (MIT, see NOTICE).
pub const DEFAULT_RESTART: &[&str] = &[
    "vi", "vim", "view", "nvim", "emacs", "man", "less", "more", "tail", "top", "htop", "btop",
    "nvtop", "iotop", "nethogs", "irssi", "weechat", "mutt",
];

impl Default for RestartRules {
    fn default() -> Self {
        Self {
            prefixes: DEFAULT_RESTART
                .iter()
                .map(|&p| vec![p.to_owned()])
                .collect(),
            followers: true,
        }
    }
}

impl RestartRules {
    pub fn none() -> Self {
        Self {
            prefixes: Vec::new(),
            followers: false,
        }
    }

    pub fn add(&mut self, pattern: &str) {
        let words: Vec<String> = pattern.split_whitespace().map(str::to_owned).collect();
        if !words.is_empty() {
            self.prefixes.push(words);
        }
    }

    pub fn matches(&self, argv: &[String]) -> bool {
        let Some((first, rest)) = argv.split_first() else {
            return false;
        };
        let program = basename(first);
        let prefix = self.prefixes.iter().any(|p| {
            p.split_first().is_some_and(|(pp, prest)| {
                basename(pp) == program
                    && prest.len() <= rest.len()
                    && prest.iter().zip(rest).all(|(a, b)| a == b)
            })
        });
        prefix || (self.followers && follows_logs(program, rest))
    }
}

/// A log follower: `journalctl`, `docker logs`, `docker compose logs`, `docker-compose logs` or
/// `kubectl logs` with `-f`, `--follow`, or a group of short flags with an f (`-fu`). `logs` has to
/// come right after the program: in `kubectl -n logs delete -f x.yaml` it's a value.
fn follows_logs(program: &str, rest: &[String]) -> bool {
    let after = match (program, rest) {
        ("journalctl", r) => r,
        ("docker", [c, l, r @ ..]) if c == "compose" && l == "logs" => r,
        ("docker" | "docker-compose" | "kubectl", [l, r @ ..]) if l == "logs" => r,
        _ => return false,
    };
    after.iter().any(|a| {
        a == "--follow"
            || (a.starts_with('-')
                && !a.starts_with("--")
                && a.len() > 1
                && a.chars().skip(1).all(|c| c.is_ascii_alphabetic())
                && a.contains('f'))
    })
}

/// What a restore does in a pane, besides activating its venv.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Start this, as if typed and Enter pressed.
    Run(Vec<String>),
    /// Type this on the prompt and leave it there, waiting for Enter.
    Type(Vec<String>),
    Nothing,
}

/// The restore action for a saved pane.
pub fn action(
    command: Option<&[String]>,
    resume: Option<&[String]>,
    rules: &RestartRules,
    type_others: bool,
) -> Action {
    if let Some(resume) = resume {
        return Action::Run(resume.to_vec());
    }
    match command {
        Some([]) => Action::Nothing,
        Some(c) if rules.matches(c) => Action::Run(c.to_vec()),
        Some(c) if type_others => Action::Type(c.to_vec()),
        _ => Action::Nothing,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|&a| a.to_owned()).collect()
    }

    #[test]
    fn interactive_shells() {
        assert!(is_interactive_shell(&s(&["bash", "--norc", "--noprofile"])));
        assert!(is_interactive_shell(&s(&["-zsh"])));
        assert!(!is_interactive_shell(&s(&["bash", "deploy.sh"])));
        assert!(!is_interactive_shell(&s(&["sh", "-c", "make"])));
        assert!(!is_interactive_shell(&s(&["vim"])));
    }

    #[test]
    fn restart_rules() {
        let mut r = RestartRules::default();
        r.add("git log");
        assert!(r.matches(&s(&["/usr/bin/nvim", "x"])));
        assert!(r.matches(&s(&["git", "log", "--oneline"])));
        assert!(!r.matches(&s(&["git", "status"])));
        assert!(!r.matches(&s(&["sudo", "vim", "/etc/x"])));
        assert!(r.matches(&s(&["journalctl", "-fu", "x"])));
        assert!(r.matches(&s(&["kubectl", "logs", "-f", "pod"])));
        assert!(r.matches(&s(&["docker", "compose", "logs", "--follow"])));
        assert!(!r.matches(&s(&["kubectl", "-n", "logs", "delete", "-f", "x.yaml"])));
        assert!(!r.matches(&s(&["journalctl", "-u", "x"])));
        assert!(!r.matches(&s(&["make", "deploy"])));
    }

    #[test]
    fn actions() {
        let r = RestartRules::default();
        let vim = s(&["vim", "x"]);
        let make = s(&["make"]);
        let resume = s(&["claude", "--resume", "x"]);
        assert_eq!(action(Some(&vim), None, &r, true), Action::Run(vim.clone()));
        assert_eq!(
            action(Some(&make), None, &r, true),
            Action::Type(make.clone())
        );
        assert_eq!(action(Some(&make), None, &r, false), Action::Nothing);
        assert_eq!(
            action(Some(&make), Some(&resume), &r, true),
            Action::Run(resume)
        );
        assert_eq!(action(None, None, &r, true), Action::Nothing);
    }
}
