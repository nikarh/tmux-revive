#!/usr/bin/env bash
# Release builds of tmux-revive, linked against glibc 2.28 or later (RHEL/Alma/Rocky 8, Debian 10, Ubuntu 18.10 and
# newer), for x86_64 and aarch64. The release files, in out/, are a .tar.gz of each, flat (`tar xz tmux-revive`
# extracts the binary): the binary, the shell hook, the README, the changelog, the licenses and NOTICE; and the SBOM of each,
# <archive>.spdx.json. Each binary carries the list of crates it was built from (cargo-auditable's .dep-v0 section),
# which `cargo audit bin`, Syft, Trivy and Grype read; the SBOM is Syft's reading of it.
#
#   scripts/package.sh [x86_64|aarch64 ...]
#
# Needs zig, cargo-zigbuild, cargo-auditable and syft (mise run package installs them) and jq.
set -euo pipefail
cd "$(dirname "$0")/.."
arches=("$@")
[[ ${#arches[@]} -gt 0 ]] || arches=(x86_64 aarch64)
glibc=2.28
version=$(cargo pkgid | sed 's/.*[#@]//')${TMUX_REVIVE_VERSION_SUFFIX:-}
files=(tmux-revive shell-hook.sh README.md CHANGELOG.md LICENSE-MIT LICENSE-APACHE NOTICE)
rm -rf out target/package
mkdir -p out
for arch in "${arches[@]}"; do
  case "${arch}" in
    x86_64 | aarch64) ;;
    *) echo "unknown architecture: ${arch}" >&2 && exit 2 ;;
  esac
  target=${arch}-unknown-linux-gnu
  rustup target add "${target}" > /dev/null
  # cargo auditable runs `cargo zigbuild` with itself as rustc's wrapper, which embeds the dependency list in the
  # binary. The suffix of the target sets the oldest glibc the binary runs with.
  cargo auditable zigbuild --locked --release --target "${target}.${glibc}"
  binary=target/${target}/release/tmux-revive

  # It must run on that glibc: no symbol of a newer version, and no library but glibc's own (a -sys crate that found a
  # system library with pkg-config would link it dynamically; SQLite has to be built in).
  newest=$(objdump -T "${binary}" | grep -o 'GLIBC_[0-9.]*' | sed 's/GLIBC_//' | sort -uV | tail -1)
  if [[ $(printf '%s\n' "${newest}" "${glibc}" | sort -V | tail -1) != "${glibc}" ]]; then
    echo "${binary} needs glibc ${newest}, newer than ${glibc}" >&2
    exit 1
  fi
  other=$(readelf -dW "${binary}" | sed -n 's/.*(NEEDED).*\[\(.*\)\]$/\1/p' \
    | grep -Ev '^(libc\.so\.6|libm\.so\.6|libpthread\.so\.0|libdl\.so\.2|librt\.so\.1|ld-linux.*)$' || true)
  if [[ -n "${other}" ]]; then
    echo "${binary} links libraries other than glibc's:" "${other//$'\n'/ }" >&2
    exit 1
  fi
  grep -q ' \.dep-v0 ' <<<"$(readelf -S -W "${binary}")" || { echo "${binary} has no dependency list" >&2; exit 1; }
  if [[ "${arch}" == "$(uname -m)" ]]; then
    reported=$("${binary}" --version | awk '{print $2}')
    [[ "${reported}" == "${version}" ]] || { echo "${binary} is ${reported}, expected ${version}" >&2; exit 1; }
  fi

  name=tmux-revive-${arch}-linux-gnu
  stage=target/package/${name}
  mkdir -p "${stage}"
  install -m 0755 "${binary}" "${stage}/tmux-revive"
  install -m 0644 scripts/shell-hook.sh README.md CHANGELOG.md LICENSE-MIT LICENSE-APACHE NOTICE "${stage}/"
  # The same files give the same archive: no owner, times or order of the machine it was made on.
  tar -C "${stage}" --owner=0 --group=0 --numeric-owner --sort=name --mtime=@0 -c "${files[@]}" \
    | gzip -9n > "out/${name}.tar.gz"
  sbom=out/${name}.tar.gz.spdx.json
  SYFT_CHECK_FOR_APP_UPDATE=false syft scan -q "out/${name}.tar.gz" -o "spdx-json=${sbom}"
  jq -e '[.packages[] | select(.name == "tmux-revive")] | length == 1' "${sbom}" > /dev/null \
    || { echo "${sbom} doesn't list the tmux-revive crate" >&2; exit 1; }
done
ls -l out
