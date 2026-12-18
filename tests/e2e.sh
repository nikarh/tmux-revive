#!/usr/bin/env bash
# End to end against real tmux servers on a socket of their own (never tmux's default one), with a
# minimal configuration: save, kill the server, restore into a fresh one and compare; then the
# daemon: restore at the server's start, a save soon after a change, no process started besides
# its tmux client, reconnecting to a new server and restoring into it, the save at shutdown.
# Usage: tests/e2e.sh [path to tmux-revive]
set -euo pipefail

BIN=$(realpath "${1:-target/debug/tmux-revive}")
SOCK=revive-e2e-$$
D=$(mktemp -d)
SAVES=$D/saves
bus_pid=
cleanup() {
	# The daemons outlive the server: they wait for it to come back.
	pkill -f "^$BIN daemon --dir $SAVES" 2> /dev/null || true
	tmux -L "$SOCK" kill-server 2> /dev/null || true
	[[ -z $bus_pid ]] || kill "$bus_pid" 2> /dev/null || true
	rm -rf "$D" "${TMUX_TMPDIR:-/tmp}/tmux-$(id -u)/$SOCK"
}
trap cleanup EXIT
T() { tmux -L "$SOCK" -f "$D/tmux.conf" "$@"; }
fail() {
	echo "FAIL: $*" >&2
	T list-panes -a -F '#{session_name}:#{window_index}.#{pane_index} #{pane_current_command} #{pane_current_path}' >&2 || true
	if [[ -f $SAVES/daemon.log ]]; then
		echo "--- daemon.log" >&2
		cat "$SAVES/daemon.log" >&2
	fi
	exit 1
}
ok() { echo "ok: $*"; }
# wait_for SECONDS COMMAND...: until COMMAND succeeds
wait_for() {
	local until=$((SECONDS + $1))
	shift
	until "$@"; do
		((SECONDS < until)) || return 1
		sleep 0.1
	done
}

cat > "$D/tmux.conf" << 'EOF'
set -g base-index 1
setw -g pane-base-index 1
set -g renumber-windows on
set -g default-command "bash --norc --noprofile"
EOF
version=$(tmux -V)
echo "$version"

# Everything that should come back: sessions, windows with names, panes with their directories and
# sizes, floating panes (tmux 3.7+), the active window and pane.
geometry() {
	T list-panes -a -F '#{session_name} #{window_index} #{?automatic-rename,(auto),#{window_name}} #{pane_index} #{pane_current_path} #{pane_width}x#{pane_height}+#{pane_left}+#{pane_top} float=#{?pane_floating_flag,1,0} #{window_active}#{pane_active}' | sort
}
pane_cmd() { T display-message -p -t "$1" '#{pane_current_command}' 2> /dev/null; }
# runs PANE PROGRAM: PANE's foreground program is PROGRAM (for wait_for, which runs it again)
runs() { [[ $(pane_cmd "$1") == "$2" ]]; }
pane_text() { T capture-pane -p -t "$1"; }
saves() { find "$SAVES" -maxdepth 1 -name '*.json' | wc -l; }
# kill-server returns before the server has exited: a client started right after reaches the
# dying server ("server exited unexpectedly").
kill_server() {
	local pid
	pid=$(T display-message -p '#{pid}')
	T kill-server
	wait_for 5 test ! -e "/proc/$pid" || fail "the server didn't exit"
}

T new-session -d -s main -x 160 -y 48 -c /tmp
T rename-window -t main:1 edit
T send-keys -t main:1.1 'less /etc/hostname' Enter
T split-window -h -t main:1 -c /usr
T send-keys -t main:1.2 'sleep 1000' Enter
T split-window -v -t main:1.2 -c /etc
T new-window -d -t main -c /var
T new-session -d -s other -x 100 -y 30 -c /
T new-window -d -t other -n 'odd #name a\b' -c /tmp
if T new-pane -d -t other:2 -x 30 -y 8 2> /dev/null; then echo "floating panes: yes"; fi
# A last window in each session (restore can't make "no last window").
T select-window -t main:2
T select-window -t main:1
T select-window -t other:2
T select-window -t other:1
T select-pane -t main:1.2
wait_for 5 runs main:1.1 less || fail "less didn't start"
wait_for 5 runs main:1.2 sleep || fail "sleep didn't start"
before=$(geometry)

"$BIN" -L "$SOCK" --dir "$SAVES" save
[[ $(saves) == 1 ]] || fail "expected one save"
"$BIN" -L "$SOCK" --dir "$SAVES" save
[[ $(saves) == 1 ]] || fail "an identical save was written"
ok "save, and an identical save isn't written again"
[[ $(stat -c %a "$SAVES") == 700 && $(stat -L -c %a "$SAVES/last") == 600 ]] || fail "save permissions"

kill_server
# A fresh server, as `tmux new-session -A -s main` starts it: the restore replaces its lone pane.
T new-session -d -s main -x 160 -y 48 -c /tmp
"$BIN" -L "$SOCK" --dir "$SAVES" restore
wait_for 5 runs main:1.1 less || fail "less wasn't started again"
after=$(geometry)
[[ $before == "$after" ]] || fail "layout differs:
--- before
$before
--- after
$after"
ok "sessions, windows, panes, layouts and floating panes come back"
typed() { [[ $(pane_text main:1.2) == *'sleep 1000'* ]]; }
wait_for 5 typed || fail "sleep 1000 isn't typed on the prompt"
[[ $(pane_cmd main:1.2) == bash ]] || fail "sleep 1000 runs: it should wait for Enter"
ok "less restarted, sleep 1000 typed on the prompt and not run"
"$BIN" -L "$SOCK" --dir "$SAVES" restore
[[ $(geometry) == "$after" ]] || fail "a second restore changed existing sessions"
ok "restoring again leaves existing sessions alone"
# sleep 1000 was typed, not run: from now on the pane is idle.
"$BIN" -L "$SOCK" --dir "$SAVES" save
kill_server

# The daemon, started from the configuration, under strace when there is one: it counts the
# programs the daemon starts.
trace=()
if command -v strace > /dev/null; then trace=(strace -f -qq -s 256 -e trace=execve -o "$D/trace"); fi
printf "run-shell -b '%s %s daemon --dir %s --interval 1s --no-shutdown-save'\n" \
	"${trace[*]}" "$BIN" "$SAVES" >> "$D/tmux.conf"
n=$(saves)
T new-session -d -s main -x 160 -y 48 -c /tmp
wait_for 10 runs main:1.1 less || fail "the daemon didn't restore"
[[ $(geometry) == "$after" ]] || fail "the daemon's restore differs"
ok "the daemon restores when the server starts"
sleep 7 # its first check, after a restore: what it restored is the last save, nothing new
[[ $(saves) == "$n" ]] || fail "the daemon saved what it had just restored: $(diff <(jq -S . "$(find "$SAVES" -name "*.json" | sort | tail -2 | head -1)") <(jq -S . "$SAVES/last"))"
more_saves() { (($(saves) > n)); }
T new-window -d -t main -c /opt
# Not the first save after it: the timer can check while the window is still being made. The
# check of the change comes once the server has been quiet.
saved_opt() { grep -q '"/opt"' "$SAVES/last"; }
wait_for 5 saved_opt || fail "the new window isn't in the save"
ok "a change is saved within seconds"
"$BIN" -L "$SOCK" --dir "$SAVES" daemon --no-shutdown-save
ok "a second daemon for the same server exits at once"
sleep 2.5 # a few more checks on the timer
# What the daemon ran: itself (and, started inside tmux, its detached copy) and tmux -C.
others() {
	grep 'execve(.*= 0$' "$D/trace" | grep -v "execve(\"$BIN\", \[\"$BIN\", \"daemon\"" \
		| grep -v 'execve("[^"]*/tmux", \["tmux", "-N", "-S", "[^"]*", "-C", "attach-session"' || true
}
clients() { grep -c 'execve(.*"-C", "attach-session".*= 0$' "$D/trace" || true; }
if [[ -f $D/trace ]]; then
	[[ -z $(others) ]] || fail "the daemon started other programs: $(others)"
	[[ $(clients) == 1 ]] || fail "the daemon started $(clients) tmux clients, not 1"
	ok "the daemon started no process besides its tmux client"
fi

# The server goes and a new one comes: the same daemon connects to it and restores. The new
# server starts no daemon of its own.
pid=$(pgrep -f "^$BIN daemon --dir $SAVES")
sed -i '/^run-shell/d' "$D/tmux.conf"
kill_server
sleep 1.5 # a few looks at the socket while there is no server
[[ -e /proc/$pid ]] || fail "the daemon exited with the server"
grep -q 'waiting for it to come back' "$SAVES/daemon.log" || fail "the daemon isn't waiting for the server"
T new-session -d -s main -x 160 -y 48 -c /tmp
wait_for 10 runs main:1.1 less || fail "the daemon didn't restore into the new server"
in_opt() { [[ $(T list-panes -a -F '#{pane_current_path}') == *$'\n'/opt* ]]; }
wait_for 5 in_opt || fail "the restore into the new server misses the window saved last"
ok "the daemon connects to a new server and restores into it"
if [[ -f $D/trace ]]; then
	[[ -z $(others) ]] || fail "the daemon started other programs: $(others)"
	ok "waiting for the server and reconnecting started nothing but tmux clients ($(clients) in all)"
fi
kill "$pid"
wait_for 5 test ! -e "/proc/$pid" || fail "the daemon didn't stop"
kill_server

# The save at shutdown, on a private bus standing in for the system bus: logind isn't there to
# give a lock, but the daemon still saves on PrepareForShutdown(true).
if command -v dbus-daemon > /dev/null && command -v dbus-send > /dev/null; then
	bus=unix:path=$D/bus
	dbus-daemon --session --nofork --address="$bus" &
	bus_pid=$!
	wait_for 5 test -S "$D/bus" || fail "dbus-daemon didn't start"
	sed -i '/^run-shell/d' "$D/tmux.conf"
	printf "run-shell -b 'DBUS_SYSTEM_BUS_ADDRESS=%s %s daemon --dir %s --interval 1h'\n" \
		"$bus" "$BIN" "$SAVES" >> "$D/tmux.conf"
	T new-session -d -s main -x 160 -y 48 -c /tmp
	listening() { grep -q 'no shutdown delay lock' "$SAVES/daemon.log" 2> /dev/null; }
	wait_for 10 listening || fail "the daemon isn't watching for shutdown"
	sleep 6 # past the first check after the restore
	# A change no notification reports: only the save at shutdown can catch it.
	T send-keys -t main:2.1 'cd /usr/share' Enter
	sleep 0.5
	n=$(saves)
	dbus-send --bus="$bus" --type=signal /org/freedesktop/login1 \
		org.freedesktop.login1.Manager.PrepareForShutdown boolean:true
	wait_for 5 more_saves || fail "no save at shutdown"
	grep -q '"/usr/share"' "$SAVES/last" || fail "the save at shutdown misses the change"
	grep -q 'shutting down' "$SAVES/daemon.log" || fail "no shutdown in the log"
	ok "the daemon saves when the machine shuts down"
	kill_server
	# With no server there's nothing to save, and the shutdown isn't held up.
	no_server() { grep -q 'waiting for it to come back' "$SAVES/daemon.log"; }
	wait_for 5 no_server || fail "the daemon didn't notice the server is gone"
	dbus-send --bus="$bus" --type=signal /org/freedesktop/login1 \
		org.freedesktop.login1.Manager.PrepareForShutdown boolean:true
	answered() { grep -q 'no tmux server, nothing to save' "$SAVES/daemon.log"; }
	wait_for 5 answered || fail "a shutdown without a server isn't answered"
	ok "a shutdown while there is no server is answered at once"
else
	echo "skipped: the save at shutdown (no dbus-daemon or dbus-send)"
fi
echo "all passed"
