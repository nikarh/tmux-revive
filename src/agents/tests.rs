//! The adapters against a fake `/proc`, ported from tmux-restore's `tests/agents-unit.sh` (MIT, see
//! NOTICE): which command each pane gets back.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use super::Env;
use crate::panes::{Action, RestartRules, action, drop_collisions, inspect};
use crate::procfs::Proc;
use crate::procfs::fake::{FakeProc, P};
use crate::shell;
use crate::testutil::TempDir;

struct World {
    tmp: TempDir,
    fake: FakeProc,
    /// Pane pids, one per window.
    panes: Vec<i32>,
}

impl World {
    fn new() -> Self {
        let tmp = TempDir::new("agents");
        let fake = FakeProc::new(&tmp.path().join("proc"));
        fs::create_dir_all(tmp.path().join("home")).unwrap();
        Self {
            tmp,
            fake,
            panes: Vec::new(),
        }
    }

    fn home(&self) -> PathBuf {
        self.tmp.path().join("home")
    }

    fn d(&self) -> &Path {
        self.tmp.path()
    }

    /// A pane: an idle shell, or a shell with `fg` in the foreground.
    fn shell(&mut self, pid: i32, cwd: &str, fg: Option<i32>) {
        self.fake.add(&P {
            pid,
            cwd,
            argv: &["/usr/bin/zsh"],
            tpgid: fg.unwrap_or(pid),
            ..P::default()
        });
        self.panes.push(pid);
    }

    fn proc(&self, pid: i32, ppid: i32, cwd: &str, start: u64, argv: &[&str]) {
        self.fake.add(&P {
            pid,
            ppid,
            cwd,
            start,
            argv,
            ..P::default()
        });
    }

    fn proc_env(&self, pid: i32, ppid: i32, cwd: &str, start: u64, argv: &[&str], env: &[&str]) {
        self.fake.add(&P {
            pid,
            ppid,
            cwd,
            start,
            argv,
            env,
            ..P::default()
        });
    }

    /// A shell running `argv` in the foreground: pane pid `pid`, the program `pid + 1`.
    fn running(&mut self, pid: i32, cwd: &str, start: u64, argv: &[&str]) {
        self.shell(pid, cwd, Some(pid + 1));
        self.proc(pid + 1, pid, cwd, start, argv);
    }

    /// What a restore does in each pane.
    fn run(&self) -> Vec<String> {
        let home = self.home();
        let env = Env {
            proc: Proc::new(self.fake.root.clone()),
            ..Env::new(&home)
        };
        let mut inspected: Vec<_> = self.panes.iter().map(|&p| inspect(&env, p)).collect();
        drop_collisions(&mut inspected);
        let rules = RestartRules::default();
        inspected
            .iter()
            .map(|i| {
                let resume = i.found.as_ref().and_then(|f| f.argv.as_deref());
                match action(i.command.as_deref(), resume, &rules, true) {
                    Action::Run(a) => format!("run: {}", shell::join(&a)),
                    Action::Type(a) => format!("type: {}", shell::join(&a)),
                    Action::Nothing => String::new(),
                }
            })
            .collect()
    }

    fn claude_registry(&self, pid: i32, session: &str, start: u64, transcript: bool) {
        let dir = self.home().join(".claude");
        fs::create_dir_all(dir.join("sessions")).unwrap();
        fs::create_dir_all(dir.join("projects/-w")).unwrap();
        fs::write(
            dir.join(format!("sessions/{pid}.json")),
            format!(
                r#"{{"pid":{pid},"sessionId":"{session}","procStart":"{start}","kind":"interactive"}}"#
            ),
        )
        .unwrap();
        if transcript {
            fs::write(dir.join(format!("projects/-w/{session}.jsonl")), "").unwrap();
        }
    }
}

fn set_mtime(path: &Path, epoch: u64) {
    fs::File::options()
        .create(true)
        .append(true)
        .open(path)
        .unwrap()
        .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(epoch))
        .unwrap();
}

#[test]
fn claude() {
    let mut w = World::new();
    w.running(
        100,
        "/w/a",
        5000,
        &["claude", "--model", "opus", "fix the bug"],
    );
    w.claude_registry(101, "S1", 5000, true);
    w.running(200, "/w/b", 5100, &["claude", "--effort", "max"]);
    w.claude_registry(201, "S2", 5100, false);
    w.running(300, "/w/c", 5200, &["claude", "-c", "--model", "opus"]);
    w.claude_registry(301, "S3", 9999, true); // stale entry
    w.running(400, "/w/d", 5300, &["claude", "--model", "opus"]); // not registered
    w.running(500, "/w/d", 5400, &["claude", "--model", "opus"]); // same dir as 401
    // The pane runs claude itself, no shell.
    w.fake.add(&P {
        pid: 600,
        cwd: "/w/f",
        start: 5500,
        argv: &["claude"],
        tpgid: 600,
        ..P::default()
    });
    w.panes.push(600);
    w.claude_registry(600, "S6", 5500, true);
    w.running(700, "/w/g", 5600, &["vim", "notes.txt"]);
    w.shell(800, "/w/h", None);
    assert_eq!(
        w.run(),
        [
            "run: claude --resume S1 --model opus",
            "run: claude --session-id S2 --effort max",
            "run: claude --continue --model opus",
            "type: claude --model opus",
            "type: claude --model opus",
            "run: claude --resume S6",
            "run: vim notes.txt",
            "",
        ]
    );
}

#[test]
fn claude_one_conversation_in_two_panes() {
    // An exact adapter restores both.
    let mut w = World::new();
    w.running(100, "/w/a", 5000, &["claude"]);
    w.claude_registry(101, "S1", 5000, true);
    w.running(200, "/w/b", 5100, &["claude", "--resume", "S1"]);
    w.claude_registry(201, "S1", 5100, true);
    assert_eq!(
        w.run(),
        ["run: claude --resume S1", "run: claude --resume S1"]
    );
}

#[test]
fn claude_subcommands() {
    // Remote Control starts again as it was; other subcommands are typed.
    let mut w = World::new();
    w.running(100, "/w/a", 5000, &["claude", "rc", "--name", "my box"]);
    w.running(200, "/w/a", 5100, &["claude", "remote-control"]);
    w.running(300, "/w/c", 5200, &["claude", "mcp", "serve"]);
    w.running(400, "/w/d", 5300, &["claude", "purge", "/w/d"]);
    w.running(500, "/w/e", 5400, &["claude", "--debug", "mcp"]);
    w.claude_registry(501, "S5", 5400, true);
    assert_eq!(
        w.run(),
        [
            "run: claude rc --name 'my box'",
            "run: claude remote-control",
            "type: claude mcp serve",
            "type: claude purge /w/d",
            "run: claude --resume S5 --debug mcp",
        ]
    );
}

#[test]
fn claude_config_dir_from_process() {
    let mut w = World::new();
    let dir = w.d().join("other-claude");
    fs::create_dir_all(dir.join("sessions")).unwrap();
    fs::write(
        dir.join("sessions/101.json"),
        r#"{"sessionId":"S9","procStart":5000,"kind":"interactive"}"#,
    )
    .unwrap();
    w.shell(100, "/w/a", Some(101));
    let var = format!("CLAUDE_CONFIG_DIR={}", dir.display());
    w.proc_env(101, 100, "/w/a", 5000, &["claude"], &[&var]);
    assert_eq!(w.run(), ["run: claude --session-id S9"]);
}

fn opencode_db(path: &Path, table: &str, rows: &[(&str, Option<&str>, &str, i64)]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let conn = rusqlite::Connection::open(path).unwrap();
    conn.execute(
        &format!(
            "CREATE TABLE {table} (id TEXT, parent_id TEXT, directory TEXT, time_updated INTEGER)"
        ),
        (),
    )
    .unwrap();
    for r in rows {
        conn.execute(
            &format!("INSERT INTO {table} VALUES (?1, ?2, ?3, ?4)"),
            (r.0, r.1, r.2, r.3),
        )
        .unwrap();
    }
}

#[test]
fn opencode_shares_one_connection_until_the_next_snapshot() {
    let mut w = World::new();
    let home = w.home();
    let path = home.join(".local/share/opencode/opencode.db");
    let updated = 1_700_000_100_000;
    opencode_db(
        &path,
        "session",
        &[
            ("ses_A", None, "/a", updated),
            ("ses_B", None, "/b", updated),
        ],
    );
    w.running(100, "/a", 5000, &["opencode"]);
    w.running(200, "/b", 5000, &["opencode"]);
    let env = Env {
        proc: Proc::new(w.fake.root.clone()),
        ..Env::new(&home)
    };
    let key = |pid| inspect(&env, pid).found.unwrap().key.unwrap();
    assert_eq!(key(100), "opencode:ses_A");
    // A second open of the same path would see the replacement database.
    let replacement = w.d().join("replacement.db");
    opencode_db(
        &replacement,
        "session_v2",
        &[
            ("ses_C", None, "/a", updated),
            ("ses_D", None, "/b", updated),
        ],
    );
    fs::rename(replacement, path).unwrap();
    assert_eq!(key(200), "opencode:ses_B");
    drop(env);
    assert_eq!(
        w.run(),
        ["run: opencode -s ses_C", "run: opencode -s ses_D"]
    );
}

#[test]
fn opencode_uses_each_databases_own_tables() {
    let mut w = World::new();
    let data = w.d().join("data");
    let first = data.join("opencode/opencode.db");
    let second = data.join("other.db");
    let updated = 1_700_000_100_000;
    opencode_db(&first, "session_v2", &[("ses_A", None, "/a", updated)]);
    opencode_db(
        &first,
        "session",
        &[
            ("ses_old", None, "/a", updated),
            ("ses_C", None, "/c", updated),
        ],
    );
    opencode_db(&second, "session", &[("ses_B", None, "/b", updated)]);
    let xdg = format!("XDG_DATA_HOME={}", data.display());
    let db = format!("OPENCODE_DB={}", second.display());
    for (pid, cwd, var) in [(100, "/a", &xdg), (200, "/b", &db), (300, "/c", &xdg)] {
        w.shell(pid, cwd, Some(pid + 1));
        w.proc_env(pid + 1, pid, cwd, 5000, &["opencode"], &[var]);
    }
    assert_eq!(
        w.run(),
        [
            "run: opencode -s ses_A",
            "run: opencode -s ses_B",
            "run: opencode -s ses_C",
        ]
    );
}

#[test]
fn opencode() {
    let mut w = World::new();
    let data = w.d().join("data");
    opencode_db(
        &data.join("opencode/opencode.db"),
        "session",
        &[
            ("ses_A1", None, "/w/a", 1_700_000_100_000),
            ("ses_A0", None, "/w/a", 1_700_000_020_000),
            ("ses_Achild", Some("ses_A1"), "/w/a", 1_700_000_200_000),
            ("ses_B1", None, "/w/b", 1_700_000_100_000),
            ("ses_F1", None, "/w/f", 1_700_000_100_000),
        ],
    );
    let e = format!("XDG_DATA_HOME={}", data.display());
    let env: &[&str] = &[&e];
    let pane = |w: &mut World, pid: i32, cwd: &str, argv: &[&str]| {
        w.shell(pid, cwd, Some(pid + 1));
        w.proc_env(pid + 1, pid, cwd, 5000, argv, env);
    };
    pane(&mut w, 100, "/w/a", &["opencode", "--model", "anthropic/x"]);
    pane(&mut w, 200, "/w/c", &["opencode", "-s", "ses_OLD"]);
    pane(&mut w, 300, "/w/b", &["opencode"]);
    pane(&mut w, 400, "/w/b", &["opencode"]);
    pane(&mut w, 500, "/w/d", &["opencode", "run", "do x"]);
    pane(&mut w, 600, "/w/e", &["opencode", "../e"]);
    pane(
        &mut w,
        700,
        "/w/f",
        &["/opt/opencode/bin/opencode.exe", "--model", "x"],
    );
    assert_eq!(
        w.run(),
        [
            "run: opencode -s ses_A1 --model anthropic/x",
            "run: opencode -s ses_OLD",
            "type: opencode",
            "type: opencode",
            "type: opencode run 'do x'",
            "run: opencode -c",
            "run: opencode -s ses_F1 --model x",
        ]
    );
}

#[test]
fn opencode_2x() {
    let mut w = World::new();
    let data = w.d().join("data");
    opencode_db(
        &data.join("opencode/opencode.db"),
        "session_v2",
        &[
            ("ses_V2", None, "/w/v", 1_700_000_100_000),
            ("ses_M1", None, "/w/m", 1_700_000_100_000),
            ("ses_S1", None, "/w/s", 1_700_000_100_000),
            ("ses_H1", None, "/w/h", 1_700_000_100_000),
        ],
    );
    let e = format!("XDG_DATA_HOME={}", data.display());
    let env: &[&str] = &[&e];
    let pane = |w: &mut World, pid: i32, cwd: &str, argv: &[&str]| {
        w.shell(pid, cwd, Some(pid + 1));
        w.proc_env(pid + 1, pid, cwd, 5000, argv, env);
    };
    pane(&mut w, 100, "/w/v", &["/opt/opencode/bin/opencode.exe"]);
    pane(&mut w, 200, "/w/m", &["opencode", "mini", "--model", "x"]);
    pane(&mut w, 300, "/w/q", &["opencode", "mini"]);
    pane(
        &mut w,
        400,
        "/w/s",
        &["opencode", "--server", "http://localhost:4096"],
    );
    pane(&mut w, 500, "/w/n", &["opencode", "service", "status"]);
    pane(&mut w, 600, "/w/p", &["opencode", "pair"]);
    pane(&mut w, 700, "/w/h", &["opencode"]);
    // 2.x's background server, started in the same directory.
    w.proc_env(
        900,
        1,
        "/w/h",
        4000,
        &["opencode", "serve", "--service"],
        env,
    );
    assert_eq!(
        w.run(),
        [
            "run: opencode -s ses_V2",
            "run: opencode mini -s ses_M1 --model x",
            "run: opencode mini -c",
            "run: opencode -s ses_S1 --server http://localhost:4096",
            "type: opencode service status",
            "type: opencode pair",
            "run: opencode -s ses_H1",
        ]
    );
}

#[test]
fn pi() {
    let mut w = World::new();
    let pi = w.d().join("pi");
    fs::create_dir_all(pi.join("sessions/--w-a--")).unwrap();
    fs::create_dir_all(pi.join("sessions/--w-b--")).unwrap();
    let f1 = pi.join("sessions/--w-a--/2023-11-14T22-15-00-000Z_1111.jsonl");
    set_mtime(&f1, 1_700_000_100);
    set_mtime(
        &pi.join("sessions/--w-a--/2023-11-14T22-00-00-000Z_0000.jsonl"),
        1_700_000_010,
    );
    set_mtime(
        &pi.join("sessions/--w-b--/2023-11-14T22-00-00-000Z_2222.jsonl"),
        1_700_000_010,
    );
    let e = format!("PI_CODING_AGENT_DIR={}", pi.display());
    for (pid, cwd) in [(100, "/w/a"), (200, "/w/b")] {
        w.shell(pid, cwd, Some(pid + 1));
        w.fake.add(&P {
            pid: pid + 1,
            ppid: pid,
            cwd,
            start: 5000,
            argv: &["pi"],
            exe: Some("/opt/node/bin/node"),
            env: &[&e],
            ..P::default()
        });
    }
    w.running(300, "/w/c", 5000, &["pi", "1000"]);
    assert_eq!(
        w.run(),
        [
            format!("run: pi --session {}", f1.display()),
            "run: pi -c".to_owned(),
            "type: pi 1000".to_owned(),
        ]
    );
}

fn rollout(path: &Path, source: &str, thread: &str, cwd: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(
        path,
        format!(
            r#"{{"type":"session_meta","payload":{{"id":"x","cwd":"{cwd}","source":{source},"thread_source":"{thread}","base_instructions":"..."}}}}"#
        ) + "\n",
    )
    .unwrap();
}

#[test]
fn first_record_reads_only_the_first_line() {
    let dir = TempDir::new("jsonl");
    let path = dir.path().join("session.jsonl");
    fs::write(&path, b"\"first\"\n\xff").unwrap();
    assert_eq!(super::first_record(&path).unwrap(), "first");

    fs::write(&path, b"\"\xff\"\n\"second\"").unwrap();
    assert!(super::first_record(&path).is_none());
}

#[test]
fn codex() {
    let mut w = World::new();
    let r = w.home().join(".codex/sessions/2026/10/31");
    let u1 = "11111111-2222-3333-4444-555555555555";
    let u2 = "66666666-7777-8888-9999-aaaaaaaaaaaa";
    let r1 = r.join(format!("rollout-2026-10-31T10-00-00-{u1}.jsonl"));
    let r2 = r.join(format!("rollout-2026-10-31T10-05-00-{u2}.jsonl"));
    rollout(&r1, r#""cli""#, "user", "/w/a");
    rollout(&r2, r#"{"subagent":"review"}"#, "subagent", "/w/a");
    set_mtime(&r1, 1_700_000_100);
    set_mtime(&r2, 1_700_000_200);
    // node wrapper -> native binary
    w.shell(100, "/w/a", Some(101));
    w.fake.add(&P {
        pid: 101,
        ppid: 100,
        cwd: "/w/a",
        start: 5000,
        argv: &["node", "/opt/codex/bin/codex", "--model", "gpt-5", "fix it"],
        exe: Some("/opt/node/bin/node"),
        ..P::default()
    });
    w.fake.set_comm(101, "MainThread");
    w.proc(
        102,
        101,
        "/w/a",
        5000,
        &["/opt/codex/native/codex", "--model", "gpt-5", "fix it"],
    );
    w.fake.open_file(102, &r1);
    w.fake.open_file(102, &r2);
    let u3 = "cccccccc-dddd-eeee-ffff-000000000000";
    let r3 = r.join(format!("rollout-2026-10-31T11-00-00-{u3}.jsonl"));
    rollout(&r3, r#""cli""#, "user", "/w/x");
    w.running(200, "/w/b", 5000, &["codex", "-C", "/w/x", "resume", u3]);
    w.fake.open_file(201, &r3);
    w.running(300, "/w/c", 5000, &["codex", "-m", "o3"]);
    w.running(400, "/w/d", 5000, &["codex", "exec", "do x"]);
    assert_eq!(
        w.run(),
        [
            format!("run: codex resume {u1} -C /w/a --model gpt-5"),
            format!("run: codex resume {u3} -C /w/x"),
            "run: codex -m o3".to_owned(),
            "type: codex exec 'do x'".to_owned(),
        ]
    );
}

fn gsession(path: &Path, id: &str, start: &str, typed: bool) {
    let mut s = format!(
        r#"{{"sessionId":"{id}","projectHash":"h","startTime":"{start}","lastUpdated":"{start}","kind":"main"}}"#
    ) + "\n";
    s += r#"{"id":"d04923d38bb0f6017037e74183378ef4","timestamp":""#;
    s += start;
    s += r#"","type":"user","content":"env"}"#;
    s += "\n";
    if typed {
        s += r#"{"id":"m1","timestamp":""#;
        s += start;
        s += r#"","type":"user","content":"hi"}"#;
        s += "\n";
    }
    fs::write(path, s).unwrap();
}

#[test]
fn gemini() {
    let mut w = World::new();
    let ghome = w.d().join("ghome");
    let g = ghome.join(".gemini");
    for slug in ["w-a", "w-b", "w-e"] {
        fs::create_dir_all(g.join("tmp").join(slug).join("chats")).unwrap();
    }
    fs::write(
        g.join("projects.json"),
        r#"{"projects":{"/w/a":"w-a","/w/b":"w-b","/w/e":"w-e"}}"#,
    )
    .unwrap();
    let g1 = "aaaaaaaa-0000-0000-0000-000000000001";
    let g0 = "aaaaaaaa-0000-0000-0000-000000000000";
    let g2 = "bbbbbbbb-0000-0000-0000-000000000002";
    let t = "2023-11-14T22:14:12.000Z"; // after the TUI started (1700000050)
    gsession(&g.join("tmp/w-a/chats/session-1.jsonl"), g1, t, true);
    gsession(
        &g.join("tmp/w-a/chats/session-0.jsonl"),
        g0,
        "2023-11-14T22:00:00.000Z",
        true,
    );
    gsession(&g.join("tmp/w-b/chats/session-2.jsonl"), g2, t, false);
    gsession(
        &g.join("tmp/w-e/chats/session-e.jsonl"),
        "eeeeeeee-0000-0000-0000-000000000001",
        t,
        true,
    );
    let e = format!("GEMINI_CLI_HOME={}", ghome.display());
    let pane = |w: &mut World, pid: i32, cwd: &str, args: &[&str]| {
        // shell -> launcher -> relaunched TUI
        w.shell(pid, cwd, Some(pid + 1));
        let mut launcher = vec!["node", "/opt/g/bin/gemini"];
        launcher.extend_from_slice(args);
        w.fake.add(&P {
            pid: pid + 1,
            ppid: pid,
            cwd,
            start: 4900,
            argv: &launcher,
            exe: Some("/opt/node/bin/node"),
            env: &[&e],
            ..P::default()
        });
        w.fake.set_comm(pid + 1, "MainThread");
        let mut tui = vec![
            "/opt/node/bin/node",
            "--max-old-space-size=99",
            "/opt/g/bin/gemini",
        ];
        tui.extend_from_slice(args);
        w.fake.add(&P {
            pid: pid + 2,
            ppid: pid + 1,
            cwd,
            start: 5000,
            argv: &tui,
            exe: Some("/opt/node/bin/node"),
            env: &[&e],
            ..P::default()
        });
        w.fake.set_comm(pid + 2, "MainThread");
    };
    pane(&mut w, 100, "/w/a", &["-m", "pro"]);
    pane(&mut w, 200, "/w/b", &["-m", "pro"]);
    pane(&mut w, 300, "/w/c", &["--resume", g0]);
    pane(&mut w, 400, "/w/d", &["-p", "do x"]);
    pane(&mut w, 500, "/w/e", &[]);
    pane(&mut w, 600, "/w/e", &[]); // two in one directory
    // An unrelated node process.
    w.fake.add(&P {
        pid: 900,
        cwd: "/w/a",
        argv: &["node", "server.js"],
        ..P::default()
    });
    w.fake.set_comm(900, "MainThread");
    assert_eq!(
        w.run(),
        [
            format!("run: gemini --resume {g1} -m pro"),
            "run: gemini -m pro".to_owned(),
            format!("run: gemini --resume {g0}"),
            "type: node /opt/g/bin/gemini -p 'do x'".to_owned(),
            "type: node /opt/g/bin/gemini".to_owned(),
            "type: node /opt/g/bin/gemini".to_owned(),
        ]
    );
}

#[test]
fn ai_memory() {
    let mut w = World::new();
    let data = w.d().join("data");
    opencode_db(
        &data.join("opencode/opencode.db"),
        "session",
        &[("ses_W1", None, "/w/a", 1_700_000_100_000)],
    );
    let e = format!("XDG_DATA_HOME={}", data.display());
    w.shell(100, "/w/a", Some(101));
    w.proc_env(
        101,
        100,
        "/w/a",
        5000,
        &[
            "/usr/local/bin/ai-memory",
            "run",
            "opencode",
            "--yolo",
            "--continue",
        ],
        &[&e],
    );
    w.proc_env(
        102,
        101,
        "/w/a",
        5000,
        &["/opt/opencode/bin/opencode.exe", "--continue", "--auto"],
        &[&e],
    );
    w.running(
        200,
        "/w/b",
        5000,
        &[
            "/usr/local/bin/ai-memory",
            "run",
            "claude",
            "--model",
            "opus",
        ],
    );
    w.proc(202, 201, "/w/b", 5000, &["claude", "--model", "opus"]);
    w.claude_registry(202, "S1", 5000, true);
    w.running(300, "/w/c", 5000, &["/usr/local/bin/ai-memory", "status"]);
    assert_eq!(
        w.run(),
        [
            "run: ai-memory run opencode -s ses_W1 --auto",
            "run: ai-memory run claude --resume S1 --model opus",
            "type: /usr/local/bin/ai-memory status",
        ]
    );
}

#[test]
fn ai_memory_nothing_written_yet() {
    let mut w = World::new();
    let data = w.d().join("data");
    opencode_db(&data.join("opencode/opencode.db"), "session", &[]);
    let e = format!("XDG_DATA_HOME={}", data.display());
    w.shell(100, "/w/a", Some(101));
    w.proc_env(
        101,
        100,
        "/w/a",
        5000,
        &[
            "/usr/local/bin/ai-memory",
            "run",
            "opencode",
            "--yolo",
            "--continue",
        ],
        &[&e],
    );
    w.proc_env(
        102,
        101,
        "/w/a",
        5000,
        &["/opt/opencode/bin/opencode.exe", "--continue", "--auto"],
        &[&e],
    );
    assert_eq!(w.run(), ["run: ai-memory run opencode -c --auto"]);
}
