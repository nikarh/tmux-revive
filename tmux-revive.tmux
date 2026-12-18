#!/usr/bin/env bash
# TPM entry point: starts the tmux-revive daemon for this server, and binds prefix + C-s (save) and
# prefix + C-r (restore). The binary is `tmux-revive` on PATH, or else bin/tmux-revive in this
# directory, downloaded from the release matching this checkout (checksum verified).
#
# Options (set them before TPM's `run` line):
#   @revive-flags        flags for `tmux-revive daemon`, e.g. '--interval 1m --capture-contents'
#   @revive-save-key     key for saving now (default C-s, 'none' for no binding)
#   @revive-restore-key  key for restoring the newest save (default C-r, 'none' for no binding)
dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)

option() {
	local v
	v=$(tmux show-option -gqv "$1")
	printf '%s' "${v:-$2}"
}

bin=$(command -v tmux-revive 2> /dev/null)
if [ -z "$bin" ]; then
	bin=$dir/bin/tmux-revive
	if ! "$dir/scripts/install-binary.sh" "$dir"; then
		tmux display-message "tmux-revive: no binary (install tmux-revive, or see $dir/README.md)"
		exit 0
	fi
fi

save_key=$(option @revive-save-key C-s)
restore_key=$(option @revive-restore-key C-r)
[ "$save_key" = none ] || tmux bind-key "$save_key" run-shell -b "'$bin' save --notify '#{client_name}'"
[ "$restore_key" = none ] || tmux bind-key "$restore_key" run-shell -b "'$bin' restore --notify '#{client_name}'"
# A daemon already running for this server (after a config reload) makes the new one exit at once.
# shellcheck disable=SC2046 # the flags are meant to be split
tmux run-shell -b "'$bin' daemon $(option @revive-flags '')"
