//! Reading a tmux-resurrect save (tab-separated lines), so that switching from tmux-resurrect
//! brings the current sessions back once. The commands tmux-restore's save hook rewrote are
//! understood too: marked `TMUX_RESTORE=1` (an agent's resume command, to be run), a venv
//! activation before the command, and a command to be typed on the prompt (`print -rz -- '…'`).
//!
//! ```text
//! pane    main 1 0 :- 1 host :/home/x 1 nvim :nvim /home/x/notes.md
//! window  main 1 :edit 0 :- {"V":2,...} off
//! grouped_session  copy main :alt :active
//! state   main
//! ```

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::shell;
use crate::snapshot::{Pane, Session, Snapshot, VERSION, Window};

/// tmux-restore's mark on a command it rewrote to be run as it is.
const MARK: &str = "TMUX_RESTORE=1 ";

/// Where tmux-resurrect keeps its `last` save, if anywhere.
pub fn default_last() -> Option<PathBuf> {
    let home = PathBuf::from(std::env::var_os("HOME")?);
    let data = std::env::var_os("XDG_DATA_HOME")
        .filter(|d| !d.is_empty())
        .map_or_else(|| home.join(".local/share"), PathBuf::from);
    [
        data.join("tmux/resurrect/last"),
        home.join(".tmux/resurrect/last"),
    ]
    .into_iter()
    .find(|p| p.is_file())
}

fn field<'a>(f: &[&'a str], i: usize) -> &'a str {
    f.get(i).copied().unwrap_or("")
}

/// A field resurrect prefixes with `:` (so that it's never empty).
fn colon<'a>(f: &[&'a str], i: usize) -> &'a str {
    let v = field(f, i);
    v.strip_prefix(':').unwrap_or(v)
}

pub fn parse(text: &str) -> Snapshot {
    let mut order: Vec<String> = Vec::new();
    let mut windows: BTreeMap<(String, u32), Window> = BTreeMap::new();
    let mut panes: BTreeMap<(String, u32), Vec<Pane>> = BTreeMap::new();
    let mut groups: Vec<(String, String)> = Vec::new();
    for line in text.lines() {
        let f: Vec<&str> = line.split('\t').collect();
        match field(&f, 0) {
            "pane" => {
                let session = field(&f, 1).to_owned();
                let Ok(widx) = field(&f, 2).parse::<u32>() else {
                    continue;
                };
                let Ok(pidx) = field(&f, 5).parse::<u32>() else {
                    continue;
                };
                if !order.contains(&session) {
                    order.push(session.clone());
                }
                let (command, resume, venv) = decode_command(colon(&f, 10));
                panes.entry((session, widx)).or_default().push(Pane {
                    index: pidx,
                    cwd: colon(&f, 7).to_owned(),
                    active: field(&f, 8) == "1",
                    command,
                    agent: None,
                    resume,
                    venv,
                    contents: None,
                });
            }
            "window" => {
                let session = field(&f, 1).to_owned();
                let Ok(idx) = field(&f, 2).parse::<u32>() else {
                    continue;
                };
                let flags = colon(&f, 5);
                let automatic_rename = field(&f, 7) != "off";
                windows.insert(
                    (session.clone(), idx),
                    Window {
                        index: idx,
                        // As tmux-revive saves them: a name tmux gives isn't kept.
                        name: if automatic_rename {
                            String::new()
                        } else {
                            colon(&f, 3).to_owned()
                        },
                        automatic_rename,
                        layout: field(&f, 6).to_owned(),
                        active: field(&f, 4) == "1",
                        last: flags.contains('-'),
                        zoomed: flags.contains('Z'),
                        panes: Vec::new(),
                    },
                );
            }
            "grouped_session" => {
                groups.push((field(&f, 1).to_owned(), field(&f, 2).to_owned()));
            }
            _ => {}
        }
    }
    let mut sessions: Vec<Session> = order
        .iter()
        .filter(|name| !groups.iter().any(|(g, _)| g == *name))
        .map(|name| {
            let windows = windows
                .iter()
                .filter(|((s, _), _)| s == name)
                .map(|((s, idx), w)| {
                    let mut w = w.clone();
                    let mut p = panes.get(&(s.clone(), *idx)).cloned().unwrap_or_default();
                    p.sort_by_key(|p| p.index);
                    w.panes = p;
                    w
                })
                .filter(|w| !w.panes.is_empty())
                .collect();
            Session {
                name: name.clone(),
                group_with: None,
                windows,
            }
        })
        .collect();
    sessions.extend(groups.into_iter().map(|(name, original)| Session {
        name,
        group_with: Some(original),
        windows: Vec::new(),
    }));
    Snapshot {
        version: VERSION,
        sessions,
    }
}

type Decoded = (Option<Vec<String>>, Option<Vec<String>>, Option<String>);

/// A saved command: (the command, the command that resumes it, the venv to activate).
fn decode_command(cmd: &str) -> Decoded {
    let mut c = cmd.trim_end();
    // A program that renamed itself (process.title) is saved with one '' per leftover byte.
    while let Some(rest) = c.strip_suffix(" ''") {
        c = rest;
    }
    let (marked, mut c) = match c.strip_prefix(MARK) {
        Some(rest) => (true, rest),
        None => (false, c),
    };
    let mut venv = None;
    if let Some(rest) = c.strip_prefix(". ")
        && let Some(end) = rest.find(" 2> /dev/null")
    {
        let path = shell::split(rest.get(..end).unwrap_or_default())
            .pop()
            .unwrap_or_default();
        if let Some(v) = path.strip_suffix("/bin/activate") {
            venv = Some(v.to_owned());
            let after = rest.get(end + " 2> /dev/null".len()..).unwrap_or_default();
            c = after.strip_prefix("; ").unwrap_or(after);
        }
    }
    if let Some(typed) = c.strip_prefix("print -rz -- ") {
        let inner = shell::split(typed).pop().unwrap_or_default();
        return (words(&inner), None, venv);
    }
    let command = words(c);
    let resume = if marked { command.clone() } else { None };
    (command, resume, venv)
}

/// A command line's words; a lone word with spaces (an escaped retitled name) is split too.
fn words(line: &str) -> Option<Vec<String>> {
    let mut w = shell::split(line);
    if let [only] = w.as_slice()
        && only.contains(' ')
    {
        w = only.split_whitespace().map(str::to_owned).collect();
    }
    (!w.is_empty()).then_some(w)
}

/// Reads a tmux-resurrect save.
pub fn load(path: &Path) -> std::io::Result<Snapshot> {
    Ok(parse(&std::fs::read_to_string(path)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|&a| a.to_owned()).collect()
    }

    #[test]
    fn parses_a_save() {
        let text = "pane\tmain\t1\t0\t:-\t1\thost\t:/home/x\t1\tnvim\t:nvim /home/x/notes.md\n\
pane\tmain\t2\t1\t:*\t1\thost\t:/home/x\t1\tbash\t:\n\
window\tmain\t1\t:edit\t0\t:-\t{\"V\":2,\"L\":{}}\toff\n\
window\tmain\t2\t:bash\t1\t:*\t{\"V\":2,\"L\":{}}\t:\n\
state\tmain\t\n";
        let snap = parse(text);
        assert_eq!(snap.sessions.len(), 1);
        let w = &snap.sessions[0].windows;
        assert_eq!(w.len(), 2);
        assert_eq!(w[0].name, "edit");
        assert!(!w[0].automatic_rename && w[0].last && !w[0].active);
        assert!(w[1].automatic_rename && w[1].active);
        assert_eq!(w[0].layout, r#"{"V":2,"L":{}}"#);
        assert_eq!(
            w[0].panes[0].command,
            Some(s(&["nvim", "/home/x/notes.md"]))
        );
        assert_eq!(w[0].panes[0].cwd, "/home/x");
        assert_eq!(w[1].panes[0].command, None);
        assert!(!snap.is_empty());
    }

    #[test]
    fn tmux_restore_commands() {
        assert_eq!(
            decode_command("TMUX_RESTORE=1 claude --resume S1 --model opus"),
            (
                Some(s(&["claude", "--resume", "S1", "--model", "opus"])),
                Some(s(&["claude", "--resume", "S1", "--model", "opus"])),
                None
            )
        );
        assert_eq!(
            decode_command("TMUX_RESTORE=1 print -rz -- 'make deploy'"),
            (Some(s(&["make", "deploy"])), None, None)
        );
        assert_eq!(
            decode_command(
                r"TMUX_RESTORE=1 . '/p/it'\''s/.venv/bin/activate' 2> /dev/null; claude --resume S1"
            ),
            (
                Some(s(&["claude", "--resume", "S1"])),
                Some(s(&["claude", "--resume", "S1"])),
                Some("/p/it's/.venv".into())
            )
        );
        assert_eq!(
            decode_command("TMUX_RESTORE=1 . '/v/bin/activate' 2> /dev/null"),
            (None, None, Some("/v".into()))
        );
        assert_eq!(
            decode_command(r"npm\ run\ dev '' '' ''"),
            (Some(s(&["npm", "run", "dev"])), None, None)
        );
        assert_eq!(decode_command(""), (None, None, None));
    }
}
