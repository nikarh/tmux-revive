#!/usr/bin/env bash
# Downloads the tmux-revive binary of the release matching this checkout's version (Cargo.toml) into
# <plugin dir>/bin. The release's SHA256SUMS must carry a good signature of the key in this checkout
# (docs/signing-key.asc), and the archive must match it. Does nothing if that version is there
# already. Used by tmux-revive.tmux when tmux-revive isn't on PATH. Needs curl and gpg.
set -euo pipefail
dir=${1:-$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)}
version=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$dir/Cargo.toml" | head -1)
bin=$dir/bin/tmux-revive
if [ -x "$bin" ] && [ "$("$bin" --version 2> /dev/null)" = "tmux-revive $version" ]; then
	exit 0
fi
case $(uname -sm) in
"Linux x86_64") asset=tmux-revive-x86_64-linux-gnu.tar.gz ;;
"Linux aarch64") asset=tmux-revive-aarch64-linux-gnu.tar.gz ;;
*)
	echo "tmux-revive: no release build for $(uname -sm); build it with cargo" >&2
	exit 1
	;;
esac
url=https://github.com/nikarh/tmux-revive/releases/download/v$version
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
curl -fsSL -o "$tmp/$asset" "$url/$asset"
curl -fsSL -o "$tmp/SHA256SUMS" "$url/SHA256SUMS"
curl -fsSL -o "$tmp/SHA256SUMS.asc" "$url/SHA256SUMS.asc"
mkdir -m 0700 "$tmp/gnupg"
gpg --homedir "$tmp/gnupg" --batch --quiet --import "$dir/docs/signing-key.asc" 2> /dev/null
gpg --homedir "$tmp/gnupg" --batch --quiet --verify "$tmp/SHA256SUMS.asc" "$tmp/SHA256SUMS"
(cd "$tmp" && grep " $asset\$" SHA256SUMS | sha256sum --check --quiet)
tar -xzf "$tmp/$asset" -C "$tmp" tmux-revive
mkdir -p "$dir/bin"
install -m 0755 "$tmp/tmux-revive" "$bin"
