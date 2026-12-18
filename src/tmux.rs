//! A tmux control-mode client (`tmux -C`): one `tmux` process for the whole connection, commands
//! sent as lines, each answered by a `%begin`/`%end` block, and notifications (`%window-add`,
//! `%sessions-changed`, ...) in between.

use std::fmt::Write as _;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::Duration;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("no tmux server at {0}")]
    NoServer(PathBuf),
    #[error("could not start tmux: {0}")]
    Spawn(std::io::Error),
    #[error("tmux connection closed")]
    Closed,
    #[error("tmux did not answer within {0:?}")]
    Timeout(Duration),
    #[error("tmux: {0}")]
    Command(String),
    #[error("writing to tmux: {0}")]
    Write(std::io::Error),
}

/// One command's output lines, or its error.
pub type Answer = Result<Vec<Vec<u8>>, Error>;

/// How long to wait for an answer to one command.
const REPLY_TIMEOUT: Duration = Duration::from_secs(10);

/// Where a tmux server listens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Socket {
    pub path: PathBuf,
}

impl Socket {
    /// `-S path`, else `-L name`, else the server this runs inside (`$TMUX`), else tmux's default.
    pub fn resolve(name: Option<&str>, path: Option<&Path>) -> Self {
        if let Some(path) = path {
            return Self {
                path: path.to_owned(),
            };
        }
        if name.is_none()
            && let Ok(tmux) = std::env::var("TMUX")
            && let Some(path) = tmux.split(',').next().filter(|p| !p.is_empty())
        {
            return Self {
                path: PathBuf::from(path),
            };
        }
        let dir = std::env::var_os("TMUX_TMPDIR")
            .filter(|d| !d.is_empty())
            .map_or_else(|| PathBuf::from("/tmp"), PathBuf::from);
        let uid = rustix::process::getuid().as_raw();
        Self {
            path: dir
                .join(format!("tmux-{uid}"))
                .join(name.unwrap_or("default")),
        }
    }

    /// The socket's name (`default` for tmux's default socket): it names the save directory, so
    /// that a test server (`tmux -L test`) never touches the saves of the real one.
    pub fn name(&self) -> String {
        self.path.file_name().map_or_else(
            || "default".to_owned(),
            |n| n.to_string_lossy().into_owned(),
        )
    }

    /// A server answers on the socket. Checked before running `tmux`, because `tmux attach` with
    /// no server starts one (with the user's configuration).
    pub fn alive(&self) -> bool {
        UnixStream::connect(&self.path).is_ok()
    }
}

/// Something tmux said outside of a command's answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Note {
    /// A `%…` notification line, such as `%window-add @3`.
    Notification(String),
    /// The connection ended (`%exit`, or tmux's output closed).
    Exit,
}

#[derive(Debug)]
struct Reply {
    ok: bool,
    lines: Vec<Vec<u8>>,
}

/// Where a connection's notes go: called on the connection's reader thread.
pub type NoteSink = Box<dyn Fn(Note) + Send>;

pub struct Control {
    child: Child,
    stdin: ChildStdin,
    replies: Receiver<Reply>,
}

impl Control {
    /// Attaches a control-mode client to the server, to any of its sessions. It doesn't receive
    /// pane output, doesn't affect window sizes, moves to another session when its own is closed,
    /// and gets layouts in tmux's JSON format (which describes floating panes).
    pub fn connect(socket: &Socket, notes: Option<NoteSink>) -> Result<Self, Error> {
        if !socket.alive() {
            return Err(Error::NoServer(socket.path.clone()));
        }
        // -N: attach-session starts a server when there is none (with the user's configuration), as
        // when the server exits between the check above and the client connecting.
        let mut child = Command::new("tmux")
            .arg("-N")
            .arg("-S")
            .arg(&socket.path)
            .args([
                "-C",
                "attach-session",
                "-f",
                "no-output,ignore-size,no-detach-on-destroy,new-layouts",
            ])
            // Inside a pane (or a run-shell job) $TMUX is set, and attach would refuse to nest.
            .env_remove("TMUX")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(Error::Spawn)?;
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            return Err(Error::Closed);
        };
        let (tx, replies) = mpsc::channel();
        thread::Builder::new()
            .name("tmux-reader".into())
            .spawn(move || read_loop(BufReader::new(stdout), &tx, notes.as_ref()))
            .map_err(Error::Spawn)?;
        let control = Self {
            child,
            stdin,
            replies,
        };
        // The first block answers the attach itself.
        let first = control.wait()?;
        if !first.ok {
            return Err(Error::Command(lines_to_string(&first.lines)));
        }
        Ok(control)
    }

    fn wait(&self) -> Result<Reply, Error> {
        match self.replies.recv_timeout(REPLY_TIMEOUT) {
            Ok(r) => Ok(r),
            Err(RecvTimeoutError::Timeout) => Err(Error::Timeout(REPLY_TIMEOUT)),
            Err(RecvTimeoutError::Disconnected) => Err(Error::Closed),
        }
    }

    /// Runs one command (no `;`: one command, one answer) and returns its output lines.
    pub fn run(&mut self, cmd: &str) -> Result<Vec<Vec<u8>>, Error> {
        self.run_all(&[cmd.to_owned()])?
            .pop()
            .ok_or(Error::Closed)?
    }

    /// Sends commands together and collects their answers in order: one round trip for all of
    /// them.
    pub fn run_all(&mut self, cmds: &[String]) -> Result<Vec<Answer>, Error> {
        let mut buf = Vec::new();
        for c in cmds {
            debug_assert!(!c.contains('\n'));
            buf.extend_from_slice(c.as_bytes());
            buf.push(b'\n');
        }
        self.stdin.write_all(&buf).map_err(Error::Write)?;
        self.stdin.flush().map_err(Error::Write)?;
        let mut out = Vec::with_capacity(cmds.len());
        for _ in cmds {
            let r = self.wait()?;
            out.push(if r.ok {
                Ok(r.lines)
            } else {
                Err(Error::Command(lines_to_string(&r.lines)))
            });
        }
        Ok(out)
    }

    /// The output of a command as text, one string per line.
    pub fn lines(&mut self, cmd: &str) -> Result<Vec<String>, Error> {
        Ok(self
            .run(cmd)?
            .iter()
            .map(|l| String::from_utf8_lossy(l).into_owned())
            .collect())
    }
}

impl Drop for Control {
    fn drop(&mut self) {
        // Closing stdin detaches the client; it exits by itself.
        let _ = self.stdin.write_all(b"\n");
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn lines_to_string(lines: &[Vec<u8>]) -> String {
    lines
        .iter()
        .map(|l| String::from_utf8_lossy(l).into_owned())
        .collect::<Vec<_>>()
        .join("; ")
}

/// Reads tmux's output: each block's lines go to `replies`, and notifications to `notes`, ending
/// with one [`Note::Exit`].
fn read_loop<R: BufRead>(mut r: R, replies: &Sender<Reply>, notes: Option<&NoteSink>) {
    let notify = |n: Note| {
        if let Some(sink) = notes {
            sink(n);
        }
    };
    let mut line = Vec::new();
    // While inside a block: its "time number flags", and the lines so far.
    let mut block: Option<(Vec<u8>, Vec<Vec<u8>>)> = None;
    loop {
        line.clear();
        match r.read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        if line.last() == Some(&b'\n') {
            line.pop();
        }
        if let Some((id, lines)) = &mut block {
            let end = line.strip_prefix(b"%end ").map(|rest| (true, rest));
            let err = line.strip_prefix(b"%error ").map(|rest| (false, rest));
            if let Some((ok, rest)) = end.or(err)
                && rest == id.as_slice()
            {
                let lines = std::mem::take(lines);
                block = None;
                if replies.send(Reply { ok, lines }).is_err() {
                    break;
                }
            } else {
                lines.push(line.clone());
            }
        } else if let Some(rest) = line.strip_prefix(b"%begin ") {
            block = Some((rest.to_vec(), Vec::new()));
        } else if line.starts_with(b"%exit") {
            break;
        } else if line.starts_with(b"%") {
            notify(Note::Notification(
                String::from_utf8_lossy(&line).into_owned(),
            ));
        }
    }
    notify(Note::Exit);
}

/// What separates the fields of a format (`-F`) that tmux lists: a character no name or path has.
pub const SEP: &str = "\x1f";

/// The fields of a line listed with [`SEP`] between them. tmux before 3.5 prints control characters
/// escaped, the separator as `\037`.
pub fn fields(line: &str) -> Vec<&str> {
    if line.contains(SEP) {
        line.split(SEP).collect()
    } else {
        line.split("\\037").collect()
    }
}

/// A session or window name as it was given, from the escaped form tmux keeps (as `vis(3)` with
/// `VIS_OCTAL | VIS_CSTYLE`: `\\` for a backslash, `\n`, `\033`, ...). tmux escapes a name it is
/// given, so a name is created from this and targeted by the escaped one.
pub fn unescape_name(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while let Some(&c) = b.get(i) {
        i += 1;
        if c != b'\\' {
            out.push(c);
            continue;
        }
        let octal = b
            .get(i..i + 3)
            .filter(|d| d.iter().all(|d| (b'0'..=b'7').contains(d)));
        let (byte, len) = match (octal, b.get(i)) {
            (Some(d), _) => (
                d.iter()
                    .fold(0u8, |n, d| n.wrapping_mul(8).wrapping_add(d - b'0')),
                3,
            ),
            (None, Some(b'\\')) => (b'\\', 1),
            (None, Some(b'n')) => (b'\n', 1),
            (None, Some(b't')) => (b'\t', 1),
            (None, Some(b'r')) => (b'\r', 1),
            (None, Some(b'a')) => (0x07, 1),
            (None, Some(b'b')) => (0x08, 1),
            (None, Some(b'v')) => (0x0b, 1),
            (None, Some(b'f')) => (0x0c, 1),
            (None, Some(b's')) => (b' ', 1),
            (None, Some(b'E')) => (0x1b, 1),
            // Not an escape (tmux before 3.6 or so keeps window names as given).
            _ => (b'\\', 0),
        };
        out.push(byte);
        i += len;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Quotes a command argument for tmux's parser: double quotes, with `\`, `"` and `$` escaped and
/// control characters as octal escapes, so that nothing is expanded and the command stays one line.
pub fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '\\' | '"' | '$' => {
                out.push('\\');
                out.push(c);
            }
            c if (c as u32) < 0x20 || c == '\x7f' => {
                let _ = write!(out, "\\{:03o}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Quotes an argument that tmux expands as a format (`-c`, `-n`, `-T`): `#` is doubled as well.
pub fn quote_format(s: &str) -> String {
    quote(&s.replace('#', "##"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unescaped() {
        assert_eq!(unescape_name(r"a\\b"), r"a\b");
        assert_eq!(unescape_name(r"x\033y\tz"), "x\x1by\tz");
        assert_eq!(unescape_name(r"w\x"), r"w\x");
        assert_eq!(unescape_name("ü\\"), "ü\\");
    }

    #[test]
    fn separated() {
        assert_eq!(fields("a\x1fb\x1f"), ["a", "b", ""]);
        assert_eq!(fields(r"a\037b"), ["a", "b"]);
    }

    #[test]
    fn quoting() {
        assert_eq!(quote("a b"), r#""a b""#);
        assert_eq!(quote(r#"$HOME "x" \"#), r#""\$HOME \"x\" \\""#);
        assert_eq!(quote("a\tb\x1f"), r#""a\011b\037""#);
        assert_eq!(quote_format("a#b"), r#""a##b""#);
    }

    #[test]
    fn parses_blocks_and_notifications() {
        let input = b"%begin 1 1 0\n%end 1 1 0\n%session-changed $0 main\n\
%begin 2 5 1\nline one\n%end 2 5 0\n%end 9 9 9\n%end 2 5 1\n\
%begin 3 6 1\nbad\n%error 3 6 1\n%exit\n";
        let (tx, rx) = mpsc::channel();
        let (ntx, nrx) = mpsc::channel::<Note>();
        let sink: NoteSink = Box::new(move |n| {
            let _ = ntx.send(n);
        });
        read_loop(&input[..], &tx, Some(&sink));
        let replies: Vec<Reply> = rx.try_iter().collect();
        assert_eq!(replies.len(), 3);
        assert!(replies[0].ok && replies[0].lines.is_empty());
        // Lines that only look like the end of another block are output.
        assert_eq!(
            replies[1].lines,
            [
                b"line one".to_vec(),
                b"%end 2 5 0".to_vec(),
                b"%end 9 9 9".to_vec()
            ]
        );
        assert!(!replies[2].ok);
        let notes: Vec<Note> = nrx.try_iter().collect();
        assert_eq!(
            notes,
            [
                Note::Notification("%session-changed $0 main".into()),
                Note::Exit
            ]
        );
    }

    #[test]
    fn socket_paths() {
        let s = Socket::resolve(Some("test"), None);
        assert!(s.path.ends_with("test"));
        assert_eq!(s.name(), "test");
        let s = Socket::resolve(None, Some(Path::new("/run/x/sock")));
        assert_eq!(s.name(), "sock");
    }
}
