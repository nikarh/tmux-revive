//! What a save holds, and taking one from a running server: one `list-panes -a` over the control
//! connection, and a few `/proc` reads per pane.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::agents::Env;
use crate::panes::{self, Inspected};
use crate::tmux::{self, Control};

pub const VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub version: u32,
    pub sessions: Vec<Session>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    pub name: String,
    /// The session shares its windows with this one (a session group): it has no windows of its
    /// own in the save.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_with: Option<String>,
    pub windows: Vec<Window>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "tmux's flags, as the save file keeps them"
)]
pub struct Window {
    pub index: u32,
    pub name: String,
    /// tmux names the window after its program (`automatic-rename`).
    pub automatic_rename: bool,
    /// As `select-layout` takes it.
    pub layout: String,
    pub active: bool,
    #[serde(default)]
    pub last: bool,
    #[serde(default)]
    pub zoomed: bool,
    pub panes: Vec<Pane>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pane {
    pub index: u32,
    pub cwd: String,
    pub active: bool,
    /// The foreground program's command line; none when the shell was idle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<Vec<String>>,
    /// The coding agent that ran there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// The command that reopens the agent's conversation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume: Option<Vec<String>>,
    /// The Python virtual environment the shell had active (from the shell hook).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub venv: Option<String>,
    /// The name of the file in `contents/` holding the pane's scrollback.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contents: Option<String>,
}

impl Snapshot {
    /// Nothing worth keeping: at most a lone idle shell per session, as a server that just started
    /// has. Such a state is never saved, and only such a server is restored into automatically.
    pub fn is_empty(&self) -> bool {
        self.sessions.iter().all(|s| {
            s.group_with.is_some()
                || match s.windows.as_slice() {
                    [] => true,
                    [w] => match w.panes.as_slice() {
                        [] => true,
                        // Scrollback doesn't count: a fresh shell has its prompt.
                        [p] => p.command.is_none(),
                        _ => false,
                    },
                    _ => false,
                }
        })
    }

    pub fn pane_count(&self) -> usize {
        self.sessions
            .iter()
            .flat_map(|s| &s.windows)
            .map(|w| w.panes.len())
            .sum()
    }
}

/// The user option the shell hook sets on its pane.
pub const VENV_OPTION: &str = "@revive-venv";

const FIELDS: &[&str] = &[
    "session_name",
    "session_grouped",
    "session_group",
    "window_index",
    "window_name",
    "automatic-rename",
    "window_layout",
    "window_active",
    "window_last_flag",
    "window_zoomed_flag",
    "pane_index",
    "pane_id",
    "pane_active",
    "pane_pid",
    "pane_current_path",
    VENV_OPTION,
];

/// The `list-panes` command that lists everything a save needs.
pub fn list_command() -> String {
    let format: Vec<String> = FIELDS.iter().map(|f| format!("#{{{f}}}")).collect();
    format!("list-panes -a -F {}", tmux::quote(&format.join(tmux::SEP)))
}

/// One pane as tmux lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[expect(clippy::struct_excessive_bools, reason = "tmux's flags")]
pub struct Row {
    pub session: String,
    pub group: Option<String>,
    pub window_index: u32,
    pub window_name: String,
    pub automatic_rename: bool,
    pub layout: String,
    pub window_active: bool,
    pub window_last: bool,
    pub zoomed: bool,
    pub pane_index: u32,
    pub pane_id: String,
    pub pane_active: bool,
    pub pane_pid: i32,
    pub cwd: String,
    pub venv: Option<String>,
}

pub fn parse_rows(lines: &[String]) -> Vec<Row> {
    lines
        .iter()
        .filter_map(|l| {
            let f = tmux::fields(l);
            let get = |i: usize| f.get(i).copied().unwrap_or("");
            if f.len() < FIELDS.len() {
                return None;
            }
            Some(Row {
                session: get(0).to_owned(),
                group: (get(1) == "1").then(|| get(2).to_owned()),
                window_index: get(3).parse().ok()?,
                window_name: get(4).to_owned(),
                automatic_rename: get(5) == "1" || get(5) == "on",
                layout: strip_pane_ids(get(6)),
                window_active: get(7) == "1",
                window_last: get(8) == "1",
                zoomed: get(9) == "1",
                pane_index: get(10).parse().ok()?,
                pane_id: get(11).to_owned(),
                pane_active: get(12) == "1",
                pane_pid: get(13).parse().ok()?,
                cwd: get(14).to_owned(),
                venv: Some(get(15).to_owned()).filter(|v| !v.is_empty()),
            })
        })
        .collect()
}

/// A layout without its pane ids (`"I":"%3"` in JSON, the fourth number of a pane in the older
/// format): they change with every restore, and `select-layout` places the panes by their order
/// without them.
fn strip_pane_ids(layout: &str) -> String {
    if !layout.starts_with('{') {
        return strip_old_pane_ids(layout).unwrap_or_else(|| layout.to_owned());
    }
    let mut out = String::with_capacity(layout.len());
    let mut rest = layout;
    while let Some(at) = rest.find("\"I\":\"%") {
        let after = rest.get(at + 6..).unwrap_or_default();
        let digits = after.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 || after.as_bytes().get(digits) != Some(&b'"') {
            out.push_str(rest.get(..at + 6).unwrap_or_default());
            rest = after;
            continue;
        }
        let mut head = rest.get(..at).unwrap_or_default();
        let mut tail = after.get(digits + 1..).unwrap_or_default();
        // The comma that separated it from its neighbour.
        if let Some(h) = head.strip_suffix(',') {
            head = h;
        } else if let Some(t) = tail.strip_prefix(',') {
            tail = t;
        }
        out.push_str(head);
        rest = tail;
    }
    out.push_str(rest);
    out
}

/// The older layout format, `<checksum>,<cell>`, without pane ids, with its checksum recomputed. A
/// cell is `WxH,X,Y` and then either `,<pane id>` or its children in `{…}` (side by side) or `[…]`
/// (one above the other). `None` if it doesn't parse.
fn strip_old_pane_ids(layout: &str) -> Option<String> {
    fn number(b: &[u8], i: &mut usize) -> Option<()> {
        let start = *i;
        while b.get(*i).is_some_and(u8::is_ascii_digit) {
            *i += 1;
        }
        (*i > start).then_some(())
    }
    fn expect(b: &[u8], i: &mut usize, c: u8) -> Option<()> {
        (b.get(*i) == Some(&c)).then(|| *i += 1)
    }
    fn cell(b: &[u8], i: &mut usize, out: &mut Vec<u8>) -> Option<()> {
        let start = *i;
        number(b, i)?;
        expect(b, i, b'x')?;
        number(b, i)?;
        expect(b, i, b',')?;
        number(b, i)?;
        expect(b, i, b',')?;
        number(b, i)?;
        out.extend_from_slice(b.get(start..*i)?);
        match b.get(*i) {
            Some(b',') if b.get(*i + 1).is_some_and(u8::is_ascii_digit) => {
                let mut j = *i + 1;
                number(b, &mut j)?;
                // A pane id, unless it's the next cell (`WxH`).
                if b.get(j) != Some(&b'x') {
                    *i = j;
                }
            }
            Some(&open @ (b'{' | b'[')) => {
                let close = if open == b'{' { b'}' } else { b']' };
                out.push(open);
                *i += 1;
                loop {
                    cell(b, i, out)?;
                    match b.get(*i) {
                        Some(b',') => {
                            out.push(b',');
                            *i += 1;
                        }
                        Some(&c) if c == close => {
                            out.push(c);
                            *i += 1;
                            break;
                        }
                        _ => return None,
                    }
                }
            }
            _ => {}
        }
        Some(())
    }
    let (_, body) = layout.split_once(',')?;
    let b = body.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    cell(b, &mut i, &mut out)?;
    if i != b.len() {
        return None;
    }
    let body = String::from_utf8(out).ok()?;
    Some(format!("{:04x},{body}", layout_checksum(&body)))
}

/// tmux's `layout_checksum`.
fn layout_checksum(body: &str) -> u16 {
    body.bytes().fold(0u16, |sum, c| {
        (sum >> 1)
            .wrapping_add((sum & 1) << 15)
            .wrapping_add(u16::from(c))
    })
}

/// Builds the snapshot from tmux's rows and what runs in each pane (`inspected`, by pane id).
pub fn build(
    rows: &[Row],
    inspected: &HashMap<String, Inspected>,
    contents: &HashMap<String, String>,
) -> Snapshot {
    let mut sessions: Vec<Session> = Vec::new();
    // The first session of each group keeps the windows.
    let mut groups: HashMap<String, String> = HashMap::new();
    for r in rows {
        if sessions.last().is_none_or(|s| s.name != r.session) {
            let group_with = r.group.as_ref().and_then(|g| {
                if let Some(first) = groups.get(g) {
                    Some(first.clone())
                } else {
                    groups.insert(g.clone(), r.session.clone());
                    None
                }
            });
            sessions.push(Session {
                name: r.session.clone(),
                group_with,
                windows: Vec::new(),
            });
        }
        let Some(session) = sessions.last_mut() else {
            continue;
        };
        if session.group_with.is_some() {
            continue;
        }
        if session
            .windows
            .last()
            .is_none_or(|w| w.index != r.window_index)
        {
            session.windows.push(Window {
                index: r.window_index,
                // A name tmux gives follows the program running: saving it would make a new save
                // each time a program starts or ends. tmux names the restored window again.
                name: if r.automatic_rename {
                    String::new()
                } else {
                    r.window_name.clone()
                },
                automatic_rename: r.automatic_rename,
                layout: r.layout.clone(),
                active: r.window_active,
                last: r.window_last,
                zoomed: r.zoomed,
                panes: Vec::new(),
            });
        }
        let Some(window) = session.windows.last_mut() else {
            continue;
        };
        let i = inspected.get(&r.pane_id).cloned().unwrap_or_default();
        let found = i.found.as_ref();
        window.panes.push(Pane {
            index: r.pane_index,
            cwd: r.cwd.clone(),
            active: r.pane_active,
            command: i.command.clone(),
            agent: found.map(|f| f.agent.to_owned()),
            resume: found.and_then(|f| f.argv.clone()),
            venv: r.venv.clone(),
            contents: contents.get(&r.pane_id).cloned(),
        });
    }
    Snapshot {
        version: VERSION,
        sessions,
    }
}

/// A snapshot and the scrollback files it refers to.
pub struct Taken {
    pub snapshot: Snapshot,
    /// File name in `contents/` -> its bytes.
    pub contents: BTreeMap<String, Vec<u8>>,
}

/// Takes a snapshot of the server. With `capture`, each pane's scrollback too.
pub fn take(control: &mut Control, home: &Path, capture: bool) -> Result<Taken, tmux::Error> {
    let rows = parse_rows(&control.lines(&list_command())?);
    let env = Env::new(home);
    let mut inspected: Vec<(String, Inspected)> = rows
        .iter()
        .map(|r| (r.pane_id.clone(), panes::inspect(&env, r.pane_pid)))
        .collect();
    let mut list: Vec<Inspected> = inspected.iter().map(|(_, i)| i.clone()).collect();
    panes::drop_collisions(&mut list);
    for ((_, i), resolved) in inspected.iter_mut().zip(list) {
        *i = resolved;
    }
    let inspected: HashMap<String, Inspected> = inspected.into_iter().collect();

    let mut files = BTreeMap::new();
    let mut names = HashMap::new();
    if capture {
        let cmds: Vec<String> = rows
            .iter()
            .map(|r| format!("capture-pane -p -e -J -S - -t {}", tmux::quote(&r.pane_id)))
            .collect();
        for (r, out) in rows.iter().zip(control.run_all(&cmds)?) {
            let Ok(lines) = out else { continue };
            let Some(text) = contents_text(&lines) else {
                continue;
            };
            let name = format!("{:016x}.txt", fnv1a(&text));
            names.insert(r.pane_id.clone(), name.clone());
            files.insert(name, text);
        }
    }
    Ok(Taken {
        snapshot: build(&rows, &inspected, &names),
        contents: files,
    })
}

/// A pane's captured lines as a file: trailing blank lines dropped, ending with a newline. None if
/// there's nothing.
fn contents_text(lines: &[Vec<u8>]) -> Option<Vec<u8>> {
    let end = lines
        .iter()
        .rposition(|l| l.iter().any(|b| !b.is_ascii_whitespace()))?;
    let mut out = Vec::new();
    for l in lines.get(..=end)? {
        out.extend_from_slice(l);
        out.push(b'\n');
    }
    Some(out)
}

/// FNV-1a, 64 bits: names scrollback files by their contents, so equal ones are stored once.
pub fn fnv1a(data: &[u8]) -> u64 {
    data.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::Found;

    fn row(session: &str, w: u32, p: u32, id: &str) -> String {
        [
            session,
            "0",
            "",
            &w.to_string(),
            "edit",
            "0",
            "LAYOUT",
            "1",
            "0",
            "0",
            &p.to_string(),
            id,
            "1",
            "42",
            "/home/x",
            "host",
            "",
        ]
        .join("\x1f")
    }

    #[test]
    fn rows_to_snapshot() {
        let lines = vec![
            row("main", 1, 1, "%1"),
            row("main", 1, 2, "%2"),
            row("main", 2, 1, "%3"),
            row("other", 1, 1, "%4"),
        ];
        let rows = parse_rows(&lines);
        assert_eq!(rows.len(), 4);
        let mut inspected = HashMap::new();
        inspected.insert(
            "%2".to_owned(),
            Inspected {
                command: Some(vec!["claude".into()]),
                found: Some(Found {
                    agent: "claude",
                    argv: Some(vec!["claude".into(), "--resume".into(), "x".into()]),
                    key: None,
                }),
            },
        );
        let s = build(&rows, &inspected, &HashMap::new());
        assert_eq!(s.sessions.len(), 2);
        assert_eq!(s.sessions[0].windows.len(), 2);
        assert_eq!(s.sessions[0].windows[0].panes.len(), 2);
        let p = &s.sessions[0].windows[0].panes[1];
        assert_eq!(p.agent.as_deref(), Some("claude"));
        assert_eq!(p.resume.as_ref().unwrap()[1], "--resume");
        assert!(!s.is_empty());
        let only_other = Snapshot {
            version: VERSION,
            sessions: vec![s.sessions[1].clone()],
        };
        assert!(only_other.is_empty());
    }

    #[test]
    fn groups_keep_windows_once() {
        let a = row("a", 1, 1, "%1").replace("a\x1f0\x1f\x1f", "a\x1f1\x1fg\x1f");
        let b = row("b", 1, 1, "%1").replace("b\x1f0\x1f\x1f", "b\x1f1\x1fg\x1f");
        let s = build(&parse_rows(&[a, b]), &HashMap::new(), &HashMap::new());
        assert_eq!(s.sessions[0].windows.len(), 1);
        assert_eq!(s.sessions[1].group_with.as_deref(), Some("a"));
        assert_eq!(s.sessions[1].windows.len(), 0);
    }

    #[test]
    fn pane_ids_stripped() {
        assert_eq!(
            strip_pane_ids(
                r#"{"V":2,"L":{"t":"v","c":[{"t":"p","i":0,"I":"%0"},{"I":"%12","t":"p"}]}}"#
            ),
            r#"{"V":2,"L":{"t":"v","c":[{"t":"p","i":0},{"t":"p"}]}}"#
        );
        // The checksum of tmux's own layout comes out the same.
        let ours = strip_old_pane_ids(
            "95e4,120x40,0,0{60x40,0,0,0,59x40,61,0[59x20,61,0,1,59x19,61,21,2]}",
        );
        assert_eq!(
            format!(
                "{:04x}",
                layout_checksum("120x40,0,0{60x40,0,0,0,59x40,61,0[59x20,61,0,1,59x19,61,21,2]}")
            ),
            "95e4"
        );
        let ours = ours.unwrap();
        assert_eq!(
            ours.split_once(',').unwrap().1,
            "120x40,0,0{60x40,0,0,59x40,61,0[59x20,61,0,59x19,61,21]}"
        );
        assert_eq!(
            &ours[..4],
            format!("{:04x}", layout_checksum(ours.split_once(',').unwrap().1))
        );
        assert_eq!(
            strip_pane_ids("bab4,120x40,0,0,4")
                .split_once(',')
                .unwrap()
                .1,
            "120x40,0,0"
        );
        assert_eq!(strip_pane_ids("not a layout"), "not a layout");
    }

    #[test]
    fn contents_trimmed() {
        let lines = vec![
            b"$ ls".to_vec(),
            b"a b".to_vec(),
            b"$ ".to_vec(),
            b"".to_vec(),
            b"  ".to_vec(),
        ];
        assert_eq!(contents_text(&lines).unwrap(), b"$ ls\na b\n$ \n");
        assert_eq!(contents_text(&[b"".to_vec()]), None);
    }
}
