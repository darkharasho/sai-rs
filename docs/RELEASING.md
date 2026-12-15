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
| Linux x86_64 | `sai-rs-<v>-x86_64.AppImage`, `sai-rs-<v>-linux-x86_64.tar.gz` | none |
| Windows x86_64 | `sai-rs-<v>-windows-x86_64.zip` | Azure Artifact Signing (`darkharasho-signing` / `public-trust`) |
| macOS universal | `sai-rs-<v>-macos-universal.dmg`, `.zip` | Developer ID, notarized and stapled |

The Linux builds use the system's GTK 3 and WebKitGTK 4.1, which most desktop distros have.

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
