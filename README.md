# tmux-revive

Saves your tmux sessions and brings them back after a reboot: sessions, windows, layouts, each pane's directory and
program, and the conversation each coding agent (Claude Code, Codex, Gemini CLI, opencode, pi) was in. It replaces
[tmux-resurrect] and [tmux-continuum] with one small program for Linux, which saves without starting any processes.

```tmux
# ~/.tmux.conf
run-shell -b 'tmux-revive daemon'
```

That line is the whole setup. The daemon restores your last save when the tmux server starts. It saves within
seconds of a change, and once more when the machine shuts down. When the server exits, the daemon waits for the next
one, and restores into it.

## TL;DR

[tmux-resurrect] and [tmux-continuum], rewritten in Rust to waste less of your laptop's battery. Where they start
hundreds of processes a minute to check and save your sessions, tmux-revive keeps one connection to tmux open and saves
only when something changed.

## Why

[tmux-resurrect] and [tmux-continuum] are shell scripts. Each check and each save runs `tmux`, `ps`, `sed`, `awk` and
others, several times per pane. A desktop with continuum checking from the status line can start hundreds of processes
a minute. Every save is written even when nothing changed, and nothing removes old saves, so their directory grows to
thousands of files.

tmux-revive's daemon stays connected to the server as a [control-mode](https://github.com/tmux/tmux/wiki/Control-Mode)
client: one `tmux` process for as long as the server runs. It asks tmux what it needs over that connection, learns of
changes from the notifications tmux sends over it, and reads the rest from `/proc`. A save that is the same as the
last one isn't written, and only the newest 20 are kept.

What it costs, measured on a server with 10 panes and checks every second: the daemon used 10 ms of CPU in 30 seconds
(about 0.3 ms a check), 4 MB of memory, and started no process besides its tmux client (checked with `strace -f`).

### Why it reads /proc

tmux knows a pane's shell and the *name* of the program in front (`#{pane_current_command}`), but not that program's
arguments. `vim notes.md` and `claude --resume 1a2b…` need their arguments to come back. Linux keeps them in `/proc`:
field 8 of `/proc/<pane pid>/stat` is the terminal's foreground process group, and
`/proc/<that pid>/cmdline` is its command line. tmux-resurrect runs `ps` to read the same thing. Reading the files
directly costs microseconds and no process. The coding agents' conversations are found the same way, from the
agent's process (its open files, its start time, its environment) and the agent's own files. This is why tmux-revive
is for Linux only.

## What comes back

- **Sessions and windows:** names, order, the active and the last window, zoom, grouped sessions. A session that
  exists already is left alone, except a fresh server's lone session (one window with an idle shell): its windows are
  replaced by the saved ones. So `tmux new-session -A -s main` comes back as `main`, with your terminal still attached.
- **Layouts:** pane sizes and positions, and floating panes on a tmux that has them.
- **Each pane's directory**, and its Python virtual environment with the [shell hook](#python-virtual-environments).
- **Programs:** editors, pagers, monitors and log followers start again: vi, vim, view, nvim, emacs, man, less, more,
  tail, top, htop, btop, nvtop, iotop, nethogs, irssi, weechat, mutt, `journalctl -f`, `docker logs -f`,
  `kubectl logs -f` and the like. Anything else is typed on the prompt without Enter, for you to run or clear.
  `--restart` adds to the list, `--no-default-restart` empties it, and `--no-type` leaves the rest out.
- **Coding agents**, on the conversation they were in, with their flags:

  | Agent | How the conversation is found | Restarted as |
  | --- | --- | --- |
  | [Claude Code](https://claude.com/claude-code) | `~/.claude/sessions/<pid>.json`, which Claude Code keeps for each running session (and updates on `/clear`) | `claude --resume <id>` |
  | [Codex CLI](https://github.com/openai/codex) | The rollout file the process has open | `codex resume <id>` |
  | [Gemini CLI](https://github.com/google-gemini/gemini-cli) | The newest chat of the directory written since the process started | `gemini --resume <id>` |
  | [opencode](https://opencode.ai) | The newest session of the directory in its database, updated since the process started | `opencode -s <id>` |
  | [pi](https://github.com/badlogic/pi-mono) | The newest session file of the directory written since the process started | `pi --session <file>` |
  | [ai-memory](https://github.com/akitaonrails/ai-memory) | The agent it runs, as above | `ai-memory run …` with that agent's command |

  The last four don't record which process has which conversation open, so they are matched by directory and only
  when one of them runs there. Otherwise they continue the directory's latest conversation. An agent started with a
  memory limit in a `systemd-run --scope` comes back in one with the same limit.
- **Scrollback**, only with `--capture-contents`. It is off by default because a terminal's history can hold
  passwords and tokens, and the saves are plain files.

Not saved: pane titles, the text of a command you typed but didn't run, and anything a program keeps in memory.

## Install

### Arch Linux

The `tmux-revive` package is in [nikarh/arch-repo](https://github.com/nikarh/arch-repo#using-the-repository). Add
that repository, then:

```sh
sudo pacman -S tmux-revive
```

It installs `/usr/bin/tmux-revive` and the shell hook as `/usr/share/tmux-revive/shell-hook.sh`.

### Release archive

Choose the archive for your architecture (`x86_64` or `aarch64`). Both builds need glibc 2.28 or later.

| Archive | SQLite |
| --- | --- |
| `tmux-revive-<arch>-linux-gnu.tar.gz` | Built in. Use this one if you're unsure. |
| `tmux-revive-<arch>-linux-gnu-system-sqlite.tar.gz` | Smaller. Needs the system's `libsqlite3.so.0` (SQLite 3.45.3 or later) even if you don't use opencode. |

[Download and verify the archive](#verifying-downloads), then install it from the same directory:

```sh
tar xzf "$archive" tmux-revive shell-hook.sh
install -m 0755 tmux-revive ~/.local/bin/
```

### [TPM]

```tmux
set -g @plugin 'nikarh/tmux-revive'
```

The plugin uses `tmux-revive` from `PATH`. Without one, it downloads the bundled archive matching the plugin's
version, checks the release signature against the key in the plugin's checkout and installs the binary in the
plugin's `bin/` directory. This needs `curl` and `gpg`.

The plugin starts the daemon and binds `prefix C-s` (save now) and `prefix C-r` (restore the
newest save). Its options, set before TPM's `run` line:

| Option | Default | |
| --- | --- | --- |
| `@revive-flags` | | Flags for the daemon, such as `'--interval 1m --capture-contents'` |
| `@revive-save-key` | `C-s` | Key for saving now, `none` for no binding |
| `@revive-restore-key` | `C-r` | Key for restoring, `none` for no binding |

### From source

```sh
cargo install --locked --git https://github.com/nikarh/tmux-revive
```

It needs Rust 1.100 or later and a C compiler. The default feature `bundled-sqlite` builds in SQLite to read
opencode's database. To link against the system's SQLite instead, install its development files and add
`--no-default-features` to the command above.

## Setup without TPM

```tmux
run-shell -b 'tmux-revive daemon'
bind C-s run-shell -b "tmux-revive save --notify '#{client_name}'"
bind C-r run-shell -b "tmux-revive restore --notify '#{client_name}'"
```

`run-shell -b` starts the daemon with the server. Started inside tmux, the daemon moves itself out of tmux's reach (a
copy of itself in a process group of its own), since tmux ends its `run-shell` jobs when the server exits. So it
outlives the server, and the next server's configuration finds it running and starts nothing. Reloading the
configuration doesn't start a second one either. With `--notify`, a key binding's save or restore shows its outcome on
the status line of the client that pressed it.

### As a systemd user service

Instead of the `run-shell` line, the daemon can run as a service of its own, which waits for the first server too:

```ini
# ~/.config/systemd/user/tmux-revive.service
[Unit]
Description=Save and restore tmux sessions

[Service]
ExecStart=/usr/bin/tmux-revive daemon
Restart=on-failure

[Install]
WantedBy=default.target
```

```sh
systemctl --user enable --now tmux-revive.service
```

It talks to tmux's default server; add `-L <name>` for another one.

### Python virtual environments

tmux can't see a shell's variables, so a hook tells it: at each prompt, when `$VIRTUAL_ENV` has changed, it sets the
pane option `@revive-venv`. A restore activates that environment again before anything else runs in the pane. Source
it from `~/.bashrc` or `~/.zshrc`:

```sh
[ -r /usr/share/tmux-revive/shell-hook.sh ] && . /usr/share/tmux-revive/shell-hook.sh
```

(For TPM: `~/.tmux/plugins/tmux-revive/scripts/shell-hook.sh`.) The hook runs `tmux` only when the environment
changes.

### Saving at shutdown

The daemon holds a logind *delay* inhibitor lock for shutdown and reboot (see `systemd-inhibit --list`). When the
machine is about to go down, it saves and then releases the lock. A save takes a few milliseconds, well within
logind's `InhibitDelayMaxSec` (5 s by default). `--no-shutdown-save` turns this off. Without a system bus (a
container, a system without logind), the daemon goes on without it and tries again every 30 seconds.

### Starting tmux with the session

If a desktop session starts tmux, the restore happens there as soon as the server is up, for example from a sway
or Hyprland configuration:

```sh
systemd-run --scope --user --slice=tmux.slice tmux new-session -A -s main
```

The server starts, the configuration starts the daemon, and the daemon fills `main` with the saved windows. Running
tmux in a scope of its own keeps its panes out of the terminal's cgroup, so closing that terminal or restarting the
compositor doesn't kill them.

## Commands and flags

```
tmux-revive [OPTIONS] <COMMAND>

Commands:
  daemon   Stay connected to the server: restore when it has just started, save when something
           changed (checked on a timer and when tmux reports a change), save at shutdown. When
           the server exits, wait for the next one and restore into it. Meant to be started
           from tmux.conf (run-shell -b 'tmux-revive daemon') or as a systemd user service.
  save     Save now
  restore  Bring back the newest save (sessions that exist already are left alone)
  import   Save a tmux-resurrect save (default: its `last`) as a tmux-revive save
  list     List the saves, newest last

Server and saves:
  -L <name>              The tmux socket name, as tmux -L
  -S <path>              The tmux socket path, as tmux -S
                         (default: the server this runs in, else tmux's default)
  --dir <dir>            Where saves go (default: $XDG_DATA_HOME/tmux-revive/<socket name>)

Saving (daemon, save):
  --capture-contents     Save each pane's scrollback too (off by default: it can hold secrets)
  --keep <n>             Keep this many saves, newest first; identical saves aren't written [20]

Daemon:
  --interval <time>      How often to check for changes: 30s, 5m, ... [30s]
  --no-restore           Don't restore when the server has just started
  --no-shutdown-save     Don't hold a logind delay lock to save at shutdown

Restoring (daemon, restore):
  --file <file>          Restore this save instead of the newest (restore only)
  --restart <command>    Also start this program again (repeatable); a command prefix by words,
                         such as 'git log' or 'ssh'
  --no-default-restart   Restart only what --restart lists (no editors, pagers, monitors, log
                         followers)
  --no-type              Leave other commands out, rather than typed on the prompt

  --notify <client>      Show the outcome on this client's status line (save, restore; for key
                         bindings: run-shell -b 'tmux-revive save --notify "#{client_name}"')
```

`RUST_LOG` sets how much is logged (`info` by default, `debug` for every notification and check). The daemon logs to
`daemon.log` in the save directory, which is started anew each time a daemon starts (not when it finds one already
running).

### How the daemon decides to save

tmux sends its control clients a notification for each change: a window or pane created, closed, renamed, resized, a
session renamed, a layout changed. A change is checked once the server has been quiet for two seconds after the latest
one, so a burst of changes is one check, and a window whose shell is still starting isn't saved half-made. A server that
never goes quiet is checked 10 seconds after the first change. The `--interval` timer checks too: a `cd` or a program
started inside a pane sends no notification. A check asks tmux for its panes (one `list-panes`), reads `/proc`, and
writes a save only if the result differs from the last one. The server's output never reaches the daemon (`no-output`).

The daemon restores only when the server is new to it. It marks a server it has seen with the global option
`@revive-seen`, so restarting the daemon, or reloading the configuration, doesn't restore again.

### When the server exits

The daemon keeps running. Twice a second it tries to connect to the server's socket, which starts no process. When a
server answers there, it attaches a new control client and goes on as with the first server: a new server doesn't
have `@revive-seen`, so the daemon restores the newest save into it. If the server is there but attaching fails (it
has no session yet), it tries again after 0.2 s, doubling up to 10 s, since each try starts a `tmux` client. The
client is started with `tmux -N`, so it never starts a server itself. A shutdown while there is no server is let
through at once: there is nothing to save. To stop the daemon, end it (`pkill -f 'tmux-revive daemon'`, or stop its
service).

## Saves

Each tmux server (socket) has its own directory, `$XDG_DATA_HOME/tmux-revive/<socket name>/` (by default
`~/.local/share/tmux-revive/default/`):

- `2026-12-18T19-43-00.123Z.json`, one JSON file per save. The format is versioned (`"version": 1`).
- `last`, a link to the newest save.
- `contents/<hash>.txt`, the scrollback of panes, with `--capture-contents`. A file serves every save with the same
  text, and is deleted when no save refers to it.
- `daemon.log`, plus the lock files `daemon.lock`, `save.lock` and `restore.lock`.

The directory is readable by you only (0700), and the files are written with mode 0600 through a temporary file and a
rename, so a crash never leaves half a save. `tmux-revive list` lists them; `tmux-revive restore --file <save>`
restores an older one.

## Moving from tmux-resurrect and tmux-continuum

1. Remove the `tmux-resurrect` and `tmux-continuum` plugins (and their `@resurrect-*` and `@continuum-*` options)
   from `~/.tmux.conf`, and add tmux-revive.
2. Import resurrect's newest save: `tmux-revive import`. It reads `~/.local/share/tmux/resurrect/last` or
   `~/.tmux/resurrect/last` (or a file you name). Until there is a save of its own, the daemon falls back to that file
   for tmux's default server anyway.
3. resurrect's directory isn't touched. Delete it when you no longer need it.

The import understands resurrect's panes, windows, layouts and grouped sessions, and the commands
[tmux-restore] writes into its saves: an agent's resume command, a venv
activation, and a command to be typed on the prompt.

## Limits

- Linux only (`/proc`, logind). tmux 3.2 or later (control clients' flags); tested with 3.2a, 3.4 and 3.8a. CI tests
  the tmux of Ubuntu 24.04 (3.4) and the current release.
- The daemon is a client of the server: `tmux list-clients` shows it, attached to a session, and that session counts
  as attached (`#{session_attached}`). It ignores sizes (`ignore-size`), so it never shrinks a window.
- The daemon outlives the server, on purpose. It stays in the cgroup it was started in: started from tmux.conf, that is
  the server's (a `systemd-run --scope` scope stays around while the daemon runs).
- A command typed on the prompt but not run isn't saved: the pane counts as an idle shell. After a restore, the
  commands typed for you are lost at the next save if you leave them unrun.
- Restoring can't recreate a session with no last window: whichever window was active before the saved one becomes
  the last.
- A program's state in memory doesn't survive: an editor comes back on its file without its undo history (unless it
  keeps one on disk), a pager at the top.
- Pane titles aren't saved: programs set them again.

## Verifying downloads

One signed `SHA256SUMS` covers all four archives and their SBOMs. Set `archive` to the name you chose
[above](#release-archive). The signature, `SHA256SUMS.asc`, is made with the key "tmux-revive releases"
(`1D7D6A27F4E93072A0015103B1A738D2A8F804B9`, ed25519, valid until 2029-12-17), which is
[`docs/signing-key.asc`](docs/signing-key.asc):

```sh
base=https://github.com/nikarh/tmux-revive/releases/latest/download
archive=tmux-revive-x86_64-linux-gnu.tar.gz
curl -fLO "$base/$archive" -O "$base/SHA256SUMS" -O "$base/SHA256SUMS.asc"
curl -fsSL https://raw.githubusercontent.com/nikarh/tmux-revive/main/docs/signing-key.asc | gpg --import
gpg --verify SHA256SUMS.asc SHA256SUMS &&
  awk -v file="$archive" '$2 == file' SHA256SUMS | sha256sum --check
```

The archives also have GitHub attestations of where they were built,
`gh attestation verify "$archive" -R nikarh/tmux-revive`, and of what they are made of (their SBOM),
`gh attestation verify "$archive" -R nikarh/tmux-revive --predicate-type https://spdx.dev/Document/v2.3`.
[docs/releasing.md](docs/releasing.md) describes the release files.

## Development

```sh
mise run check   # fmt, clippy, shellcheck, unit tests, cargo-deny, the end-to-end test
mise run e2e     # the end-to-end test alone: needs tmux, strace, dbus-daemon, dbus-send and jq
```

The end-to-end test (`tests/e2e.sh`) runs its own tmux servers on a socket of their own, never the default one, and a
private D-Bus bus for the shutdown save.

## Credits

The coding agent adapters, the restart list and the venv hook are ported from
[tmux-restore] by Andrew Boldi, which adds them to tmux-resurrect as
shell scripts. Its MIT license is in [NOTICE](NOTICE).

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT) at your option.

[tmux-resurrect]: https://github.com/tmux-plugins/tmux-resurrect
[tmux-continuum]: https://github.com/tmux-plugins/tmux-continuum
[tmux-restore]: https://github.com/andrewboldi/tmux-restore
[TPM]: https://github.com/tmux-plugins/tpm
