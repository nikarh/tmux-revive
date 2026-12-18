#!/usr/bin/env bash
# Release archives for x86_64 and aarch64 on glibc 2.28 or later. Each architecture gets a
# binary with SQLite built in and one linked to libsqlite3.so.0 (-system-sqlite). Each archive
# in out/ has an SPDX SBOM from Syft, which reads cargo-auditable's .dep-v0 section.
#
#   scripts/package.sh [x86_64|aarch64 ...]
#
# Needs zig, cargo-zigbuild, cargo-auditable and syft (mise run package installs them), jq and libsqlite3.so.0.
set -euo pipefail
cd "$(dirname "$0")/.."
arches=("$@")
[[ ${#arches[@]} -gt 0 ]] || arches=(x86_64 aarch64)
glibc=2.28
version=$(cargo pkgid | sed 's/.*[#@]//')${TMUX_REVIVE_VERSION_SUFFIX:-}
files=(tmux-revive shell-hook.sh README.md CHANGELOG.md LICENSE-MIT LICENSE-APACHE NOTICE)
rm -rf out target/package
mkdir -p out

# Both builds write the same Cargo output path. Check and archive each before building the next.
package() {
  local suffix=$1 expected=$2
  local binary=target/${target}/release/tmux-revive
  local name=tmux-revive-${arch}-linux-gnu${suffix}
  local newest dynamic other reported stage sbom
  newest=$(objdump -T "${binary}" | grep -o 'GLIBC_[0-9.]*' | sed 's/GLIBC_//' | sort -uV | tail -1)
  if [[ $(printf '%s\n' "${newest}" "${glibc}" | sort -V | tail -1) != "${glibc}" ]]; then
    echo "${binary} needs glibc ${newest}, newer than ${glibc}" >&2
    exit 1
  fi
  dynamic=$(readelf -dW "${binary}")
  other=$(sed -n 's/.*(NEEDED).*\[\(.*\)\]$/\1/p' <<<"$dynamic" \
    | grep -Ev '^(libc\.so\.6|libm\.so\.6|libpthread\.so\.0|libdl\.so\.2|librt\.so\.1|ld-linux.*)$' || true)
  if [[ "$other" != "$expected" ]] || grep -Eq '\((RPATH|RUNPATH)\)' <<<"$dynamic"; then
    echo "$name has unexpected dynamic dependencies or a library search path" >&2
    echo "$dynamic" >&2
    exit 1
  fi
  grep -q ' \.dep-v0 ' <<<"$(readelf -S -W "${binary}")" || { echo "${binary} has no dependency list" >&2; exit 1; }
  if [[ "${arch}" == "$(uname -m)" ]]; then
    reported=$("${binary}" --version | awk '{print $2}')
    [[ "${reported}" == "${version}" ]] || { echo "${binary} is ${reported}, expected ${version}" >&2; exit 1; }
  fi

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
}

for arch in "${arches[@]}"; do
  case "${arch}" in
    x86_64 | aarch64) ;;
    *) echo "unknown architecture: ${arch}" >&2 && exit 2 ;;
  esac
  target=${arch}-unknown-linux-gnu
  rustup target add "${target}" > /dev/null
  # cargo-auditable embeds the dependency list. The target suffix sets the glibc floor.
  build=(cargo auditable zigbuild --locked --release --target "${target}.${glibc}")
  "${build[@]}"
  package "" ""

  # Build a link-time library from the same Cargo-locked SQLite source for each architecture.
  # Only the SONAME goes into the executable. Keep pkg-config from finding the host library.
  manifest=$(cargo metadata --locked --format-version 1 --filter-platform "$target" \
    | jq -er '.packages[] | select(.name == "libsqlite3-sys") | .manifest_path')
  libdir=$PWD/target/package/sqlite-$arch
  mkdir -p "$libdir"
  zig cc -target "$arch-linux-gnu.$glibc" -shared -fPIC -Wl,-soname,libsqlite3.so.0 \
    "${manifest%/*}/sqlite3/sqlite3.c" -o "$libdir/libsqlite3.so"
  SQLITE3_LIB_DIR="$libdir" SQLITE3_NO_PKG_CONFIG=1 SQLITE3_STATIC=0 "${build[@]}" --no-default-features
  package -system-sqlite libsqlite3.so.0
done
ls -l out
