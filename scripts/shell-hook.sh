# shellcheck shell=bash
# tmux-revive's shell hook, for bash and zsh: at each prompt, tells tmux which Python virtual
# environment this pane has active (the pane option @revive-venv), so that a restore activates it
# again. It runs tmux only when that changes. Ported from tmux-restore's shell hook (MIT, see NOTICE). Source it from ~/.bashrc or ~/.zshrc:
#   [ -r /usr/share/tmux-revive/shell-hook.sh ] && . /usr/share/tmux-revive/shell-hook.sh
if [ -n "${TMUX_PANE:-}" ]; then
	_tmux_revive_venv() {
		local last_status=$? # handed back, for prompts that show the last exit status
		# The first prompt always reports, in case the pane's previous shell left a venv behind.
		if [ -n "${_tmux_revive_venv_seen:-}" ] && [ "${VIRTUAL_ENV:-}" = "${_tmux_revive_venv_last:-}" ]; then
			return $last_status
		fi
		_tmux_revive_venv_seen=1
		_tmux_revive_venv_last=${VIRTUAL_ENV:-}
		if [ -n "$_tmux_revive_venv_last" ]; then
			tmux set-option -p -t "$TMUX_PANE" @revive-venv "$_tmux_revive_venv_last"
		else
			tmux set-option -pu -t "$TMUX_PANE" @revive-venv
		fi > /dev/null 2>&1
		return $last_status
	}
	if [ -n "${ZSH_VERSION:-}" ]; then
		autoload -Uz add-zsh-hook && add-zsh-hook precmd _tmux_revive_venv
	elif [ -n "${BASH_VERSION:-}" ]; then
		# After a newline rather than a ';': PROMPT_COMMAND may already end with one.
		case ${PROMPT_COMMAND:-} in
		*_tmux_revive_venv*) ;;
		*) PROMPT_COMMAND="${PROMPT_COMMAND:+$PROMPT_COMMAND
}_tmux_revive_venv" ;;
		esac
	fi
fi
