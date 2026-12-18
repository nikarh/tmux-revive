//! Bringing a save back: sessions, windows, panes and layouts, then each pane's program.

use std::collections::HashMap;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use tracing::{debug, warn};

use crate::agents::Env;
use crate::error::Result;
use crate::panes::{self, Action, RestartRules};
use crate::shell;
use crate::snapshot::{Pane, Snapshot, Window};
use crate::store::Store;
use crate::tmux::{self, Control, quote, quote_format};

pub struct Options<'a> {
    pub rules: &'a RestartRules,
    /// Type commands that aren't restarted on the prompt, waiting for Enter.
    pub type_others: bool,
    pub store: &'a Store,
    pub home: &'a Path,
    /// How long to wait for a restored shell to show its prompt before typing into it anyway.
    pub prompt_timeout: Duration,
}

#[derive(Debug, Default)]
pub struct Report {
    pub restored: Vec<String>,
    /// Sessions that exist already and aren't empty: left alone.
    pub skipped: Vec<String>,
    pub panes: usize,
}

/// A pane of the running server.
#[derive(Debug, Clone)]
struct Live {
    session: String,
    window_id: String,
    pane_pid: i32,
}

fn live(c: &mut Control) -> Result<Vec<Live>> {
    let fmt = "#{session_name}\x1f#{window_id}\x1f#{pane_pid}";
    Ok(c.lines(&format!("list-panes -a -F {}", quote(fmt)))?
        .iter()
        .filter_map(|l| {
            let f = tmux::fields(l);
            Some(Live {
                session: (*f.first()?).to_owned(),
                window_id: (*f.get(1)?).to_owned(),
                pane_pid: f.get(2)?.parse().ok()?,
            })
        })
        .collect())
}

/// tmux's version (`3.8a` is 3.8), if it's a release.
fn version(c: &mut Control) -> Option<(u32, u32)> {
    let line = c
        .lines("display-message -p \"#{version}\"")
        .ok()?
        .into_iter()
        .next()?;
    parse_version(&line)
}

fn parse_version(s: &str) -> Option<(u32, u32)> {
    let (major, rest) = s.split_once('.')?;
    let minor: String = rest.chars().take_while(char::is_ascii_digit).collect();
    Some((major.parse().ok()?, minor.parse().ok()?))
}

fn option(c: &mut Control, name: &str) -> String {
    c.lines(&format!("show-options -gv {name}"))
        .ok()
        .and_then(|l| l.into_iter().next())
        .unwrap_or_default()
}

/// What `default-shell -c` runs after printing a pane's scrollback: the shell tmux would have
/// started (a login shell, as tmux starts it), or `default-command`.
fn shell_after_contents(default_shell: &str, default_command: &str) -> String {
    if !default_command.is_empty() {
        return format!("exec {default_command}");
    }
    let sh = shell::quote(default_shell);
    match crate::procfs::basename(default_shell) {
        "bash" | "zsh" | "ksh" | "mksh" => format!("exec -l {sh}"),
        "fish" => format!("exec {sh} -l"),
        _ => format!("exec {sh}"),
    }
}

/// The width and height a layout was made for.
fn layout_size(layout: &str) -> Option<(u32, u32)> {
    if layout.starts_with('{') {
        let v: serde_json::Value = serde_json::from_slice(layout.as_bytes()).ok()?;
        let l = v.get("L")?;
        let dim = |k: &str| u32::try_from(l.get(k)?.as_u64()?).ok();
        Some((dim("w")?, dim("h")?))
    } else {
        // "csum,WxH,x,y,..."
        let (w, h) = layout.split(',').nth(1)?.split_once('x')?;
        Some((w.parse().ok()?, h.parse().ok()?))
    }
}

/// A restored window.
struct Created<'w> {
    window: &'w Window,
    id: String,
    first_pane: String,
}

struct Restorer<'a, 'b> {
    c: &'b mut Control,
    o: &'b Options<'a>,
    after_contents: String,
    /// Whether tmux escapes a name given to `new-window -n` (3.7 and later), as it does session
    /// names: then saved window names are in that form too.
    escapes_window_names: bool,
    /// Restored panes and what to type into them.
    pending: Vec<(String, Vec<(String, bool)>)>,
    report: Report,
}

/// Restores `snap` into the server. A session that exists is left alone, unless it is as a fresh
/// server has it (one window, one idle shell): then the saved windows replace that one. Your
/// terminal stays attached to it, so `tmux new-session -A -s main` comes back as `main`.
pub fn restore(c: &mut Control, snap: &Snapshot, o: &Options) -> Result<Report> {
    let default_shell = option(c, "default-shell");
    let default_command = option(c, "default-command");
    let escapes = version(c).is_none_or(|v| v >= (3, 7));
    let mut r = Restorer {
        c,
        o,
        after_contents: shell_after_contents(&default_shell, &default_command),
        escapes_window_names: escapes,
        pending: Vec::new(),
        report: Report::default(),
    };
    let current = live(r.c)?;
    let env = Env::new(o.home);
    for s in &snap.sessions {
        if s.group_with.is_some() || s.windows.is_empty() {
            continue;
        }
        let mine: Vec<&Live> = current.iter().filter(|l| l.session == s.name).collect();
        let placeholder = match mine.as_slice() {
            [] => r.new_session(&s.name, &s.windows)?,
            [only] if panes::inspect(&env, only.pane_pid).command.is_none() => {
                only.window_id.clone()
            }
            _ => {
                r.report.skipped.push(s.name.clone());
                continue;
            }
        };
        r.session(&s.name, &s.windows, &placeholder)?;
        r.report.restored.push(s.name.clone());
    }
    let names: Vec<String> = live(r.c)?.into_iter().map(|l| l.session).collect();
    for s in &snap.sessions {
        if let Some(original) = &s.group_with
            && !names.contains(&s.name)
            && names.contains(original)
        {
            let cmd = format!(
                "new-session -d -s {} -t {}",
                quote(&tmux::unescape_name(&s.name)),
                quote(&format!("={original}"))
            );
            if let Err(e) = r.c.run(&cmd) {
                warn!(session = %s.name, "could not restore the grouped session: {e}");
            } else {
                r.report.restored.push(s.name.clone());
            }
        }
    }
    r.type_commands()?;
    Ok(r.report)
}

impl Restorer<'_, '_> {
    /// Creates the session; returns its first window, which is a placeholder.
    fn new_session(&mut self, name: &str, windows: &[Window]) -> Result<String> {
        let (w, h) = windows
            .iter()
            .filter_map(|w| layout_size(&w.layout))
            .fold((80, 24), |(w, h), (lw, lh)| (w.max(lw), h.max(lh)));
        let cwd = windows
            .first()
            .and_then(|w| w.panes.first())
            .map_or("", |p| p.cwd.as_str());
        let cmd = format!(
            "new-session -d -s {} -x {w} -y {h} -c {} -P -F {}",
            quote(&tmux::unescape_name(name)),
            quote_format(cwd),
            quote("#{window_id}")
        );
        Ok(self.c.lines(&cmd)?.into_iter().next().unwrap_or_default())
    }

    /// The shell command a restored pane starts with: its scrollback printed, then the shell.
    fn pane_command(&self, p: &Pane) -> String {
        let Some(path) = p
            .contents
            .as_ref()
            .map(|c| self.o.store.contents_path(c))
            .filter(|p| p.is_file())
        else {
            return String::new();
        };
        let script = format!(
            "cat {}; {}",
            shell::quote(&path.to_string_lossy()),
            self.after_contents
        );
        format!(" {}", quote(&script))
    }

    /// Runs commands whose failure isn't fatal: each error is logged.
    fn batch(&mut self, cmds: &[String], what: &str) -> Result<()> {
        for out in self.c.run_all(cmds)? {
            if let Err(e) = out {
                warn!("{what}: {e}");
            }
        }
        Ok(())
    }

    fn session(&mut self, name: &str, windows: &[Window], placeholder: &str) -> Result<()> {
        let created = self.create_windows(name, windows)?;
        self.create_panes(&created)?;
        if let Err(e) = self
            .c
            .run(&format!("kill-window -t {}", quote(placeholder)))
        {
            debug!("removing the placeholder window: {e}");
        }
        self.window_indices(name, &created)?;
        self.finish(&created)
    }

    /// The windows, appended after whatever the session has, each with its first pane.
    fn create_windows<'w>(
        &mut self,
        name: &str,
        windows: &'w [Window],
    ) -> Result<Vec<Created<'w>>> {
        let target = quote(&format!("={name}:"));
        let cmds: Vec<String> = windows
            .iter()
            .map(|w| {
                let mut cmd = format!(
                    "new-window -d -t {target} -P -F {}",
                    quote("#{window_id}\x1f#{pane_id}")
                );
                if !w.automatic_rename {
                    cmd += " -n ";
                    cmd += &quote_format(&if self.escapes_window_names {
                        tmux::unescape_name(&w.name)
                    } else {
                        w.name.clone()
                    });
                }
                if let Some(p) = w.panes.first() {
                    cmd += " -c ";
                    cmd += &quote_format(&p.cwd);
                    cmd += &self.pane_command(p);
                }
                cmd
            })
            .collect();
        let mut created = Vec::new();
        for (w, out) in windows.iter().zip(self.c.run_all(&cmds)?) {
            match out {
                Ok(lines) => {
                    let line = lines
                        .first()
                        .map(|l| String::from_utf8_lossy(l).into_owned());
                    if let Some((id, first)) =
                        line.as_deref().and_then(|l| match tmux::fields(l)[..] {
                            [id, first] => Some((id, first)),
                            _ => None,
                        })
                    {
                        created.push(Created {
                            window: w,
                            id: id.to_owned(),
                            first_pane: first.to_owned(),
                        });
                    }
                }
                Err(e) => warn!(
                    session = name,
                    window = w.index,
                    "could not create the window: {e}"
                ),
            }
        }
        Ok(created)
    }

    /// The other panes, then the layout. Each splits the first pane, so they are created last to
    /// first; the layout is evened out after each split, so that there's room for the next.
    fn create_panes(&mut self, created: &[Created]) -> Result<()> {
        let mut cmds = Vec::new();
        for c in created {
            for p in c.window.panes.iter().skip(1).rev() {
                cmds.push(format!(
                    "split-window -d -t {} -c {}{}",
                    quote(&c.first_pane),
                    quote_format(&p.cwd),
                    self.pane_command(p)
                ));
                cmds.push(format!("select-layout -t {} tiled", quote(&c.id)));
            }
            if !c.window.layout.is_empty() {
                cmds.push(format!(
                    "select-layout -t {} {}",
                    quote(&c.id),
                    quote(&c.window.layout)
                ));
            }
        }
        self.batch(&cmds, "restoring panes")
    }

    /// The active pane, zoom and the active and last windows; and what to type.
    fn finish(&mut self, created: &[Created]) -> Result<()> {
        let mut cmds = Vec::new();
        for c in created {
            let ids = self.c.lines(&format!(
                "list-panes -t {} -F {}",
                quote(&c.id),
                quote("#{pane_id}")
            ))?;
            for (p, id) in c.window.panes.iter().zip(&ids) {
                self.queue(id, p);
                self.report.panes += 1;
            }
            if let Some((_, id)) = c.window.panes.iter().zip(&ids).find(|(p, _)| p.active) {
                cmds.push(format!("select-pane -t {}", quote(id)));
                if c.window.zoomed {
                    cmds.push(format!("resize-pane -Z -t {}", quote(id)));
                }
            }
        }
        for flag in [|w: &Window| w.last, |w: &Window| w.active] {
            if let Some(c) = created.iter().find(|c| flag(c.window)) {
                cmds.push(format!("select-window -t {}", quote(&c.id)));
            }
        }
        self.batch(&cmds, "restoring panes and windows")
    }

    /// Moves the windows to their saved numbers. With `renumber-windows` on, tmux numbers them
    /// itself, in the saved order.
    fn window_indices(&mut self, name: &str, created: &[Created]) -> Result<()> {
        let renumber = self
            .c
            .lines(&format!(
                "display-message -p -t {} {}",
                quote(&format!("={name}:")),
                quote("#{renumber-windows}")
            ))?
            .into_iter()
            .next()
            .is_some_and(|v| v == "1" || v == "on");
        if renumber {
            return Ok(());
        }
        // Out of the way first, so that no target number is taken.
        let mut cmds: Vec<String> = Vec::new();
        for (i, c) in created.iter().enumerate() {
            cmds.push(format!(
                "move-window -d -s {} -t {}",
                quote(&c.id),
                quote(&format!("={name}:{}", 100_000 + i))
            ));
        }
        for c in created {
            cmds.push(format!(
                "move-window -d -s {} -t {}",
                quote(&c.id),
                quote(&format!("={name}:{}", c.window.index))
            ));
        }
        self.batch(&cmds, "numbering the windows")
    }

    /// Works out what to type into a restored pane: its venv's activation, and its program.
    fn queue(&mut self, pane_id: &str, p: &Pane) {
        let activate = p
            .venv
            .as_ref()
            .map(|v| Path::new(v).join("bin/activate"))
            .filter(|a| a.is_file())
            .map(|a| format!(". {}", shell::quote(&a.to_string_lossy())));
        let action = panes::action(
            p.command.as_deref(),
            p.resume.as_deref(),
            self.o.rules,
            self.o.type_others,
        );
        let keys: Vec<(String, bool)> = match (action, activate) {
            (Action::Run(argv), Some(a)) => vec![(format!("{a}; {}", shell::join(&argv)), true)],
            (Action::Run(argv), None) => vec![(shell::join(&argv), true)],
            (Action::Type(argv), Some(a)) => vec![(a, true), (shell::join(&argv), false)],
            (Action::Type(argv), None) => vec![(shell::join(&argv), false)],
            (Action::Nothing, Some(a)) => vec![(a, true)],
            (Action::Nothing, None) => Vec::new(),
        };
        if !keys.is_empty() {
            self.pending.push((pane_id.to_owned(), keys));
        }
    }

    /// Types into each pane once its shell shows a prompt (the cursor has left column 0), so that
    /// the text lands on the prompt rather than ahead of it.
    fn type_commands(&mut self) -> Result<()> {
        let deadline = Instant::now() + self.o.prompt_timeout;
        let fmt = quote("#{pane_id}\x1f#{cursor_x}");
        while !self.pending.is_empty() {
            let cursor: HashMap<String, u32> = self
                .c
                .lines(&format!("list-panes -a -F {fmt}"))?
                .iter()
                .filter_map(|l| {
                    let [id, x] = tmux::fields(l)[..] else {
                        return None;
                    };
                    Some((id.to_owned(), x.parse().ok()?))
                })
                .collect();
            let late = Instant::now() >= deadline;
            let (ready, wait): (Vec<_>, Vec<_>) = std::mem::take(&mut self.pending)
                .into_iter()
                .partition(|(id, _)| late || cursor.get(id).is_none_or(|&x| x > 0));
            self.pending = wait;
            let mut cmds = Vec::new();
            for (id, keys) in ready {
                for (text, enter) in keys {
                    cmds.push(format!("send-keys -t {} -l {}", quote(&id), quote(&text)));
                    if enter {
                        cmds.push(format!("send-keys -t {} Enter", quote(&id)));
                    }
                }
            }
            self.batch(&cmds, "typing into a restored pane")?;
            if !self.pending.is_empty() {
                thread::sleep(Duration::from_millis(50));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        assert_eq!(parse_version("3.8a"), Some((3, 8)));
        assert_eq!(parse_version("3.4"), Some((3, 4)));
        assert_eq!(parse_version("3.10"), Some((3, 10)));
        assert_eq!(parse_version("next-3.9"), None);
        assert_eq!(parse_version("master"), None);
    }

    #[test]
    fn sizes() {
        assert_eq!(
            layout_size(r#"{"V":2,"L":{"t":"p","w":196,"h":55,"x":0,"y":0}}"#),
            Some((196, 55))
        );
        assert_eq!(
            layout_size("bab4,120x40,0,0[120x20,0,0,4]"),
            Some((120, 40))
        );
        assert_eq!(layout_size(""), None);
    }

    #[test]
    fn after_contents() {
        assert_eq!(
            shell_after_contents("/usr/bin/bash", ""),
            "exec -l /usr/bin/bash"
        );
        assert_eq!(
            shell_after_contents("/usr/bin/fish", ""),
            "exec /usr/bin/fish -l"
        );
        assert_eq!(shell_after_contents("/bin/sh", ""), "exec /bin/sh");
        assert_eq!(shell_after_contents("/bin/sh", "zsh -l"), "exec zsh -l");
    }
}
