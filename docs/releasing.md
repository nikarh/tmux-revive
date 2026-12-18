# Releasing

## How a release happens

1. Run the **Create a release PR** workflow (Actions → Create a release PR → patch / minor / major). It bumps the
   version in `Cargo.toml`, regenerates `CHANGELOG.md` with git-cliff from the conventional commits, and opens a pull
   request titled `Release vX.Y.Z` with the release notes as its body.
2. Review and merge it. The **Release** workflow tags the merge commit and creates the GitHub release with the notes.
3. The **Publish** workflow builds tmux-revive for x86_64 and aarch64 with zig and cargo-auditable, which embeds the
   list of crates in the binary, linked against glibc 2.28. It checks that each needs no newer glibc and no library
   but glibc's own, signs GitHub attestations of the provenance and the SBOM of each archive, writes `SHA256SUMS`
   and its GPG signature, and uploads them with the archives and their SBOMs to the release.

Every push to `main` also updates the `latest` pre-release (the **Latest** workflow): the tag moves to the new
commit, the notes list the unreleased changes, and Publish uploads the same files, signed the same way, with the
version marked as a build of main (`0.1.1-dev.205+abc1234`: the commits up to it, so it grows with every push, and
the commit; from `TMUX_REVIVE_VERSION_SUFFIX`). The pre-release is never marked as GitHub's latest release, so
`releases/latest` keeps pointing at the newest `vX.Y.Z`.

Asset names never change, so `https://github.com/nikarh/tmux-revive/releases/latest/download/<name>` always points
at the newest file:

| Asset | Contents |
| --- | --- |
| `tmux-revive-x86_64-linux-gnu.tar.gz` | The binary for x86_64, linked against glibc (2.28 or later: RHEL/Alma/Rocky 8, Debian 10, Ubuntu 18.10 and newer) |
| `tmux-revive-aarch64-linux-gnu.tar.gz` | The same for aarch64 |
| `tmux-revive-<arch>-linux-gnu.tar.gz.spdx.json` | The SBOM of each archive (SPDX 2.3 JSON, by Syft): the crates its binary is built from |
| `SHA256SUMS`, `SHA256SUMS.asc` | Checksums of all of the above and their detached GPG signature |

Each archive is flat: `tmux-revive` (mode 0755), `shell-hook.sh`, `README.md`, `CHANGELOG.md`, `LICENSE-MIT`,
`LICENSE-APACHE` and `NOTICE`, so `curl -L <url> | tar xz tmux-revive` extracts the executable. Publish deletes any file a release
has that the new build doesn't, so older names go away from `latest` too. The TPM plugin
(`scripts/install-binary.sh`) downloads the archive of the release matching the checkout's version and checks the
signature with the key in the checkout, so a release must keep these names.

Dependabot's pull requests are merged by the **Auto-merge** workflow once every required check is green.

## One-time setup

### Release bot and the `release` environment

The release workflows act as a GitHub App (`nikarh-release-bot`), like the other nikarh repositories: the app needs
*Contents* and *Pull requests* read & write, and to be installed on the repository. The `release` environment
(Settings → Environments) only allows the `main` and `release` branches and `v*` tags, and holds these secrets:

| Secret | Value |
| --- | --- |
| `APP_CLIENT_ID` | The app's client ID (`Iv…`, on the app's settings page) |
| `APP_PRIVATE_KEY` | A private key of the app (PEM) |
| `GPG_PRIVATE_KEY` | ASCII armored private key that signs `SHA256SUMS` |
| `GPG_PASSPHRASE` | Its passphrase |

```sh
gh secret set APP_CLIENT_ID --env release --repo nikarh/tmux-revive --body <client id>
gh secret set APP_PRIVATE_KEY --env release --repo nikarh/tmux-revive < release-bot.private-key.pem
```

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
