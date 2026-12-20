# Releasing

## How a release happens

1. Run the **Create a release PR** workflow (Actions → Create a release PR → patch / minor / major). It bumps the
   version in `Cargo.toml`, regenerates `CHANGELOG.md` with git-cliff from the conventional commits, and opens a pull
   request titled `Release vX.Y.Z` (branch `release`, label `release`) with the release notes as its body. It runs
   cargo and git-cliff in one job with a read-only token, and commits, pushes and opens the pull request in another
   that runs only git and gh. A pull request opened with the workflow's own token gets its checks only once they are
   approved, so the workflow approves the runs of the commit it pushed.
2. Review and merge it. The **Release** workflow tags the merge commit, creates the GitHub release with the notes, and
   calls **Publish**: a release created with the workflow's token starts no workflows itself.
3. **Publish** publishes only a tag whose commit is on `main`. It builds both SQLite variants for x86_64 and aarch64
   from the tag, signs GitHub attestations of the provenance and the SBOM of each archive, writes `SHA256SUMS` and its
   GPG signature, and uploads them with the four archives and their SBOMs.

Each of Publish's jobs holds one credential at most: the build (cargo, zig, syft, mise) runs with a read-only token
and no secrets; the attestations with GitHub's OIDC token alone; the signature with the GPG key and no token, running
only gpg and coreutils (`scripts/sign-release.sh`, fetched from the commit being published); the upload with a token
that can write to the release, running only gh, on the files the other jobs handed over.

`mise run package` builds the same files in `out/`. Zig targets glibc 2.28 and cargo-auditable embeds the list
of crates. For the system build, Zig compiles a shared library for each target from the SQLite source in the
locked `libsqlite3-sys` crate. It is used only at link time. The executable loads `libsqlite3.so.0` from the
user's system. The script checks the glibc versions, dynamic dependencies and embedded crate list, and runs
each native binary with `--version`, so the build host needs the SQLite runtime too.

Every push to `main` also updates the `latest` pre-release (the **Latest** workflow): the tag moves to the new
commit, the notes list the unreleased changes, and Publish uploads the same files, signed the same way, with the
version marked as a build of main (`0.1.1-dev.205+abc1234`: the commits up to it, so it grows with every push, and
the commit; from `TMUX_REVIVE_VERSION_SUFFIX`). The pre-release is never marked as GitHub's latest release, so
`releases/latest` keeps pointing at the newest `vX.Y.Z`.

Asset names never change, so `https://github.com/nikarh/tmux-revive/releases/latest/download/<name>` always points
at the newest file:

| Asset | Contents |
| --- | --- |
| `tmux-revive-x86_64-linux-gnu.tar.gz` | x86_64, glibc 2.28 or later, SQLite built in |
| `tmux-revive-aarch64-linux-gnu.tar.gz` | aarch64, glibc 2.28 or later, SQLite built in |
| `tmux-revive-x86_64-linux-gnu-system-sqlite.tar.gz` | x86_64, glibc 2.28 or later, needs `libsqlite3.so.0` (SQLite 3.45.3 or later) |
| `tmux-revive-aarch64-linux-gnu-system-sqlite.tar.gz` | aarch64, glibc 2.28 or later, needs `libsqlite3.so.0` (SQLite 3.45.3 or later) |
| `<archive>.spdx.json` | The SBOM of each `.tar.gz` archive (SPDX 2.3 JSON, by Syft) |
| `SHA256SUMS`, `SHA256SUMS.asc` | Checksums of all of the above and their detached GPG signature |

Each archive is flat: `tmux-revive` (mode 0755), `shell-hook.sh`, `README.md`, `CHANGELOG.md`, `LICENSE-MIT`,
`LICENSE-APACHE` and `NOTICE`, so `curl -L <url> | tar xz tmux-revive` extracts the executable. Publish deletes any file a release
has that the new build doesn't, so older names go away from `latest` too. The TPM plugin
(`scripts/install-binary.sh`) downloads the bundled archive of the release matching the checkout's version and checks the
signature with the key in the checkout, so a release must keep these names.

Dependabot proposes an update only once its release is a week old. The **Auto-merge** workflow merges its pull
requests once every required check is green, except the GitHub Actions updates, which are merged by hand after a
look at what changed: actions run next to the release credentials.

## One-time setup

### The `release` environment

Everything runs with the workflows' own `GITHUB_TOKEN`. The `release` environment (Settings → Environments) only
allows the `main` branch and `v*` tags, and holds the signing key, the only secret:

| Secret | Value |
| --- | --- |
| `GPG_PRIVATE_KEY` | ASCII armored private key that signs `SHA256SUMS` |
| `GPG_PASSPHRASE` | Its passphrase |

### GPG signing key

"tmux-revive releases" (`1D7D6A27F4E93072A0015103B1A738D2A8F804B9`, ed25519, until 2029-12-17) is in the maintainer's GPG
keyring, its passphrase in the desktop keyring (`secret-tool lookup service tmux-revive-release-gpg`). The public key is
[`signing-key.asc`](signing-key.asc). To set the secrets again:

```sh
secret-tool lookup service tmux-revive-release-gpg | gh secret set GPG_PASSPHRASE --env release --repo nikarh/tmux-revive
secret-tool lookup service tmux-revive-release-gpg \
  | gpg --batch --pinentry-mode loopback --passphrase-fd 0 --armor \
    --export-secret-keys 1D7D6A27F4E93072A0015103B1A738D2A8F804B9 \
  | gh secret set GPG_PRIVATE_KEY --env release --repo nikarh/tmux-revive
```
