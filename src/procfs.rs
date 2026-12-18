//! Reading processes from `/proc`: no processes are started, a few small files are read per pane.
//!
//! The root is configurable so that tests can point it at a fake tree.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Interpreters whose first non-flag argument is the program actually being run
/// (`node /usr/bin/gemini` is gemini).
const INTERPRETERS: &[&str] = &[
    "node", "nodejs", "bun", "deno", "python", "ruby", "perl", "sh", "bash", "dash", "zsh",
];

fn is_interpreter(exe: &str) -> bool {
    INTERPRETERS.contains(&exe) || exe.starts_with("python3")
}

/// The fields of `/proc/<pid>/stat` that are used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stat {
    pub ppid: i32,
    /// The foreground process group of the process's controlling terminal.
    pub tpgid: i32,
    /// Start time in clock ticks after boot.
    pub start: u64,
}

#[derive(Debug, Clone)]
pub struct Proc {
    root: PathBuf,
}

impl Default for Proc {
    fn default() -> Self {
        Self::new("/proc")
    }
}

impl Proc {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    fn path(&self, pid: i32, file: &str) -> PathBuf {
        self.root.join(pid.to_string()).join(file)
    }

    pub fn stat(&self, pid: i32) -> Option<Stat> {
        let raw = fs::read(self.path(pid, "stat")).ok()?;
        parse_stat(&raw)
    }

    /// The command line, one element per argument. A process that rewrote its title
    /// (`process.title` in node, `setproctitle`) shows up as one argument followed by padding: that
    /// argument is split on whitespace, which is what was meant.
    pub fn argv(&self, pid: i32) -> Option<Vec<String>> {
        let raw = fs::read(self.path(pid, "cmdline")).ok()?;
        let argv = parse_cmdline(&raw);
        (!argv.is_empty()).then_some(argv)
    }

    /// The executable's name as the kernel keeps it (at most 15 bytes).
    pub fn comm(&self, pid: i32) -> Option<String> {
        let raw = fs::read(self.path(pid, "comm")).ok()?;
        let s = String::from_utf8_lossy(&raw);
        Some(s.trim_end_matches('\n').to_owned())
    }

    pub fn cwd(&self, pid: i32) -> Option<PathBuf> {
        fs::read_link(self.path(pid, "cwd")).ok()
    }

    pub fn exe(&self, pid: i32) -> Option<PathBuf> {
        fs::read_link(self.path(pid, "exe")).ok()
    }

    /// Direct children, from every thread's `children` file.
    pub fn children(&self, pid: i32) -> Vec<i32> {
        let mut out = Vec::new();
        let Ok(tasks) = fs::read_dir(self.root.join(pid.to_string()).join("task")) else {
            return out;
        };
        for task in tasks.flatten() {
            if let Ok(s) = fs::read_to_string(task.path().join("children")) {
                out.extend(s.split_whitespace().filter_map(|p| p.parse::<i32>().ok()));
            }
        }
        out
    }

    /// The value of an environment variable as the process started with it.
    pub fn env(&self, pid: i32, name: &str) -> Option<String> {
        let raw = fs::read(self.path(pid, "environ")).ok()?;
        raw.split(|&b| b == 0).find_map(|var| {
            let rest = var.strip_prefix(name.as_bytes())?.strip_prefix(b"=")?;
            Some(String::from_utf8_lossy(rest).into_owned())
        })
    }

    /// The paths of the files the process has open.
    pub fn open_files(&self, pid: i32) -> Vec<PathBuf> {
        let Ok(fds) = fs::read_dir(self.path(pid, "fd")) else {
            return Vec::new();
        };
        fds.flatten()
            .filter_map(|fd| fs::read_link(fd.path()).ok())
            .collect()
    }

    /// The cgroup path of the process (cgroup v2).
    pub fn cgroup(&self, pid: i32) -> Option<String> {
        let s = fs::read_to_string(self.path(pid, "cgroup")).ok()?;
        s.lines()
            .find_map(|l| l.strip_prefix("0::"))
            .map(str::to_owned)
    }

    /// Every pid in the tree.
    pub fn pids(&self) -> Vec<i32> {
        let Ok(entries) = fs::read_dir(&self.root) else {
            return Vec::new();
        };
        entries
            .flatten()
            .filter_map(|e| e.file_name().to_str()?.parse().ok())
            .collect()
    }

    /// Boot time, seconds since the epoch.
    fn btime(&self) -> Option<u64> {
        let s = fs::read_to_string(self.root.join("stat")).ok()?;
        s.lines()
            .find_map(|l| l.strip_prefix("btime "))
            .and_then(|v| v.trim().parse().ok())
    }

    /// When the process started, in seconds since the epoch.
    pub fn start_epoch(&self, pid: i32) -> Option<u64> {
        let ticks = self.stat(pid)?.start;
        Some(self.btime()? + ticks / clock_ticks())
    }

    /// The program's name: argv\[0\] without its directory or, for a script run by an interpreter,
    /// the script's name without `.js`/`.mjs`/`.cjs`/`.py`.
    pub fn name(&self, pid: i32) -> Option<String> {
        let argv = self.argv(pid)?;
        let exe = basename(argv.first()?);
        if is_interpreter(exe)
            && let Some(script) = argv.iter().skip(1).find(|a| !a.starts_with('-'))
        {
            let script = basename(script);
            let script = [".js", ".mjs", ".cjs", ".py"]
                .iter()
                .find_map(|ext| script.strip_suffix(ext))
                .unwrap_or(script);
            return Some(script.to_owned());
        }
        Some(exe.to_owned())
    }

    /// The arguments after the program, and after the script for an interpreter:
    /// `node /usr/bin/gemini -m pro` gives `-m pro`.
    pub fn args(&self, pid: i32) -> Option<Vec<String>> {
        let argv = self.argv(pid)?;
        let exe = basename(argv.first()?);
        let mut i = 1;
        if is_interpreter(exe) {
            while argv.get(i).is_some_and(|a| a.starts_with('-')) {
                i += 1;
            }
            i += 1;
        }
        Some(argv.get(i..).map_or_else(Vec::new, <[String]>::to_vec))
    }

    /// No other process of the same program works in `pid`'s directory, not counting its own parent
    /// and children (a wrapper, a relaunched child). With `filter`, only processes it accepts count.
    /// Adapters that can only tell sessions apart by directory use this, so that two panes never get
    /// the same conversation.
    pub fn alone_in_cwd(&self, pid: i32, filter: Option<&dyn Fn(i32) -> bool>) -> bool {
        let (Some(comm), Some(name), Some(cwd)) = (self.comm(pid), self.name(pid), self.cwd(pid))
        else {
            return false;
        };
        let parent = self.stat(pid).map(|s| s.ppid);
        for p in self.pids() {
            if p == pid || Some(p) == parent || self.stat(p).is_some_and(|s| s.ppid == pid) {
                continue;
            }
            if self.comm(p).as_deref() != Some(&comm)
                || self.name(p).as_deref() != Some(&name)
                || self.cwd(p).as_deref() != Some(&cwd)
            {
                continue;
            }
            if filter.is_some_and(|f| !f(p)) {
                continue;
            }
            return false;
        }
        true
    }
}

/// The file name part of a path given as a string.
pub fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

pub fn mtime(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).and_then(|m| m.modified()).ok()
}

pub fn epoch_secs(t: SystemTime) -> u64 {
    t.duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn clock_ticks() -> u64 {
    rustix::param::clock_ticks_per_second().max(1)
}

fn parse_stat(raw: &[u8]) -> Option<Stat> {
    // "pid (comm) state ppid pgrp session tty_nr tpgid ...": comm may contain spaces and parentheses,
    // so the fields are counted from the last ')'.
    let close = raw.iter().rposition(|&b| b == b')')?;
    let rest = String::from_utf8_lossy(raw.get(close + 1..)?).into_owned();
    let fields: Vec<&str> = rest.split_whitespace().collect();
    // fields[0] is the state (field 3 of the file).
    Some(Stat {
        ppid: fields.get(1)?.parse().ok()?,
        tpgid: fields.get(5)?.parse().ok()?,
        start: fields.get(19)?.parse().ok()?,
    })
}

fn parse_cmdline(raw: &[u8]) -> Vec<String> {
    let mut parts: Vec<&[u8]> = raw.split(|&b| b == 0).collect();
    // A trailing NUL leaves an empty last element.
    if parts.last().is_some_and(|p| p.is_empty()) {
        parts.pop();
    }
    let padded = parts.len() > 1 && parts.iter().skip(1).all(|p| p.is_empty());
    let mut argv: Vec<String> = parts
        .iter()
        .map(|p| String::from_utf8_lossy(p).into_owned())
        .collect();
    if padded || (argv.len() == 1 && argv.first().is_some_and(|a| a.contains(' '))) {
        // A retitled process: "npm run dev" followed by NULs, or one string with spaces.
        let title = argv.first().cloned().unwrap_or_default();
        argv = title.split_whitespace().map(str::to_owned).collect();
    }
    argv
}

#[cfg(test)]
pub mod fake {
    //! A fake `/proc` tree for tests.
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::path::{Path, PathBuf};

    pub struct FakeProc {
        pub root: PathBuf,
    }

    /// One fake process.
    pub struct P<'a> {
        pub pid: i32,
        pub ppid: i32,
        pub cwd: &'a str,
        /// Start, clock ticks after boot.
        pub start: u64,
        pub argv: &'a [&'a str],
        pub exe: Option<&'a str>,
        pub env: &'a [&'a str],
        pub tpgid: i32,
    }

    impl Default for P<'_> {
        fn default() -> Self {
            Self {
                pid: 0,
                ppid: 1,
                cwd: "/",
                start: 10,
                argv: &[],
                exe: None,
                env: &[],
                tpgid: -1,
            }
        }
    }

    impl FakeProc {
        pub fn new(root: &Path) -> Self {
            fs::create_dir_all(root).unwrap();
            // So that a START of 5000 ticks (50 s at 100 Hz) is 1700000050.
            fs::write(root.join("stat"), "cpu 0 0 0\nbtime 1700000000\n").unwrap();
            Self {
                root: root.to_owned(),
            }
        }

        pub fn add(&self, p: &P) {
            let dir = self.root.join(p.pid.to_string());
            let task = dir.join("task").join(p.pid.to_string());
            fs::create_dir_all(dir.join("fd")).unwrap();
            fs::create_dir_all(&task).unwrap();
            let mut cmdline = Vec::new();
            for a in p.argv {
                cmdline.extend_from_slice(a.as_bytes());
                cmdline.push(0);
            }
            fs::write(dir.join("cmdline"), cmdline).unwrap();
            let first = p.argv.first().copied().unwrap_or("");
            let comm: String = super::basename(first).chars().take(15).collect();
            fs::write(dir.join("comm"), format!("{comm}\n")).unwrap();
            fs::write(
                dir.join("stat"),
                format!(
                    "{} ({comm}) S {} 0 0 0 {} 0 0 0 0 0 0 0 0 0 20 0 1 0 {} 0 0\n",
                    p.pid, p.ppid, p.tpgid, p.start
                ),
            )
            .unwrap();
            symlink(p.cwd, dir.join("cwd")).unwrap();
            let exe = p.exe.map_or_else(
                || {
                    if first.starts_with('/') {
                        first.to_owned()
                    } else {
                        format!("/usr/bin/{first}")
                    }
                },
                str::to_owned,
            );
            symlink(exe, dir.join("exe")).unwrap();
            let mut environ = Vec::new();
            for e in p.env {
                environ.extend_from_slice(e.as_bytes());
                environ.push(0);
            }
            fs::write(dir.join("environ"), environ).unwrap();
            fs::write(task.join("children"), "").unwrap();
            let parent = self
                .root
                .join(p.ppid.to_string())
                .join("task")
                .join(p.ppid.to_string())
                .join("children");
            if let Ok(mut s) = fs::read_to_string(&parent) {
                s += &p.pid.to_string();
                s.push(' ');
                fs::write(parent, s).unwrap();
            }
        }

        pub fn set_comm(&self, pid: i32, comm: &str) {
            fs::write(
                self.root.join(pid.to_string()).join("comm"),
                format!("{comm}\n"),
            )
            .unwrap();
        }

        pub fn open_file(&self, pid: i32, path: &Path) {
            let fd = self.root.join(pid.to_string()).join("fd");
            let n = fs::read_dir(&fd).unwrap().count();
            symlink(path, fd.join(n.to_string())).unwrap();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stat_with_odd_comm() {
        let raw = b"42 (a b) c) S 7 42 42 34816 99 4194304 0 0 0 0 0 0 0 0 20 0 1 0 12345 0 0\n";
        assert_eq!(
            parse_stat(raw),
            Some(Stat {
                ppid: 7,
                tpgid: 99,
                start: 12345
            })
        );
    }

    #[test]
    fn cmdline_forms() {
        assert_eq!(parse_cmdline(b"nvim\0/x y\0"), ["nvim", "/x y"]);
        assert_eq!(parse_cmdline(b"npm run dev\0\0\0\0"), ["npm", "run", "dev"]);
        assert_eq!(parse_cmdline(b"npm run dev"), ["npm", "run", "dev"]);
        assert_eq!(parse_cmdline(b"bash\0"), ["bash"]);
        assert_eq!(parse_cmdline(b""), Vec::<String>::new());
    }

    #[test]
    fn name_and_args() {
        let dir = std::env::temp_dir().join(format!("revive-proc-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let f = fake::FakeProc::new(&dir);
        f.add(&fake::P {
            pid: 5,
            argv: &[
                "node",
                "--max-old-space-size=9",
                "/opt/g/bin/gemini.js",
                "-m",
                "pro",
            ],
            ..Default::default()
        });
        let p = Proc::new(&dir);
        assert_eq!(p.name(5).as_deref(), Some("gemini"));
        assert_eq!(p.args(5).unwrap(), ["-m", "pro"]);
        assert_eq!(p.start_epoch(5), Some(1_700_000_000));
        fs::remove_dir_all(&dir).unwrap();
    }
}
