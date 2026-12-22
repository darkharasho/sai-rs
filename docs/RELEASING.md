# Releasing sai-rs

1. Bump `version` under `[workspace.package]` in `Cargo.toml`, run `cargo check` so
   `Cargo.lock` follows, and commit.
2. Tag and push: `git tag v<version> && git push origin v<version>`.
3. `.github/workflows/release.yml` builds every platform. It publishes the GitHub
   release (with generated notes and `SHA256SUMS`) only after all of them have
   built and passed their signing checks.

A manual run (Actions → release → Run workflow) builds and signs everything but
doesn't publish. Use it to try the pipeline.

## What gets built

| Platform | Assets | Signing |
| --- | --- | --- |
| Linux x86_64 | `sai-rs-<v>-x86_64.AppImage`, `sai-rs-<v>-linux-x86_64.tar.gz`, debug info `sai-rs-<v>-linux-x86_64-debug.tar.gz` | none |
| Linux x86_64 (Flatpak) | `sai-rs-<v>-x86_64.flatpak` (single-file bundle, `io.github.darkharasho.SaiRs`; updated by `flatpak update`, not the in-app updater) | none |
| Windows x86_64 | `sai-rs-<v>-windows-x86_64.zip` | Azure Artifact Signing (`darkharasho-signing` / `public-trust`) |
| macOS universal | `sai-rs-<v>-macos-universal.dmg`, `.zip` | Developer ID, notarized and stapled |
| sai-assist (helper app) | `sai-assist-<v>-windows-x86_64.exe` (signed like sai-rs.exe), `sai-assist-<v>-x86_64.AppImage`, `sai-assist-<v>-macos-universal.zip` (signed, notarized), plus unversioned copies `sai-assist-windows.exe`, `sai-assist-linux.AppImage`, `sai-assist-macos.zip` for `releases/latest/download/` links | as above |

The in-app updater only considers assets named `sai-rs-*`, so the sai-assist files never get picked up as sai-rs updates.

The Linux builds use the system's GTK 3 and WebKitGTK 4.1, which most desktop distros have.
The Flatpak uses the `org.gnome.Platform//50` runtime instead.
Linking them costs every launch about 43 ms and 43 MB RSS (see the GTK item in
`docs/POLISH.md`). Only the app pays it: provider CLIs reach its MCP tools over
localhost HTTP, so no second `sai-rs` process (the old `mcp-bridge` helper) starts
per chat, and there's no helper binary to ship or update.

The AppImage is built with a pinned `appimagetool` and type2 runtime, both
checked against their published SHA-256s in `release.yml`. GitHub Actions are
pinned to commits too; bump them on purpose, with the tag in the comment.

## Toolchain

`rust-toolchain.toml` pins the Rust version for local builds and CI. Its
`channel` must equal `rust-version` in `Cargo.toml` (CI fails otherwise), so
CI also proves the declared minimum version builds. Bump both together.

## Crash reports

A panic writes a report to `<data dir>/sai-rs/crash/` and the next launch
points at it; stderr also goes to `<data dir>/sai-rs/logs/sai-rs.log`. Users
can attach either to an issue: reports show the home directory as `~` and hold
nothing from the environment.

Release binaries are stripped, so a report's symbolic backtrace is mostly
`<unknown>`. Its `frames (module+offset)` list (Linux and macOS) resolves
against the Linux debug info, published as
`sai-rs-<v>-linux-x86_64-debug.tar.gz`:

```sh
tar -xzf sai-rs-<v>-linux-x86_64-debug.tar.gz
addr2line -f -C -e sai-rs.debug 0x1b4c317 0x3e4bf22 …   # the sai-rs+0x… offsets
```

macOS dSYMs and Windows PDBs aren't kept yet.

## Auto-update

The app checks `releases/latest` on start and every 6 hours (`[update] check`
in settings; debug builds only check when asked via *Check For Updates*). When a
newer version exists, the status bar shows `update <v> available`. Clicking it
downloads the platform's asset, checks it against `SHA256SUMS`, and swaps the
installed copy in place: the AppImage, the tarball's binary, the Windows exe, or
the `.app` bundle. The chip then reads `restart to update`.

To try the updater against the latest release, run a build with
`SAI_RS_UPDATE_FROM=0.0.1`. It then treats itself as 0.0.1.

## Secrets

| Secret | Source |
| --- | --- |
| `AZURE_TENANT_ID`, `AZURE_CLIENT_ID`, `AZURE_CLIENT_SECRET` | `~/.claude/templates/windows-signing/set-azure-signing-secrets.sh sai-rs` |
| `CSC_LINK` (base64 .p12), `CSC_KEY_PASSWORD` | Developer ID Application certificate, from 1Password |
| `APPLE_ID`, `APPLE_APP_SPECIFIC_PASSWORD`, `APPLE_TEAM_ID` | notarization credentials, from 1Password |

The Windows verify step prints only the signature status. Never print the
certificate subject in logs or release notes.
