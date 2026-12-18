When adding dependencies to the project don't edit files - use package managers to always get the latest version.
Commit your changes. Use conventional commits. Split logical changes to individual commits.
Before committing run `mise run fmt`, then `mise run ci` (rustfmt check, clippy, shellcheck, unit tests) and, for
anything that touches saving, restoring or the daemon, `mise run e2e`.

Commit messages, pull requests, code, tests and docs describe bugs and their fixes, in general terms: what goes
wrong, under which conditions, and what changed. Never frame them around a particular machine, setup or data set
("on my laptop", "with my sessions"), and don't carry over its details: its session and window names, paths, or
what runs where.

## Testing against tmux

- Never touch a tmux server you didn't start: no `tmux kill-server`, `send-keys` or anything else without `-L <a
  socket of your own>` (or `-S`). The default server holds someone's work. `tests/e2e.sh` runs on `-L
  revive-e2e-<pid>`; do the same by hand, and when done kill that server and remove its socket file from
  `/tmp/tmux-<uid>/`.
- tmux behaves differently across versions. CI runs the end-to-end test with Ubuntu 24.04's tmux (3.4: the older
  layout format, control characters escaped in what it prints) and the current one (JSON layouts, floating panes).
  When changing what is asked of tmux or how its answers are read, check both, and keep the unit tests' samples of
  each format.
- The daemon must start no process besides its tmux client, one per server it connects to (and, started inside
  tmux, the detached copy of itself): the end-to-end test checks with `strace -f`. Read `/proc` or ask tmux over the
  control connection instead.
- Every `tmux` the program starts gets `-N`: a client that finds no server would otherwise start one, with the user's
  configuration.

## Documentation

The README is the documentation: every change to behaviour updates it in the same commit (and the `--help` text in
`src/main.rs`, which the README repeats). Write like the existing text: plain, precise, no marketing. Don't document
behaviour the code doesn't have.
