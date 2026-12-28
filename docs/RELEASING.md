# Releasing sai-rs

1. Bump `version` under `[workspace.package]` in `Cargo.toml`, run `cargo check` so
   `Cargo.lock` follows, and commit.
2. Tag and push: `git tag v<version> && git push origin v<version>`.
3. `.github/workflows/release.yml` builds every platform. It publishes the GitHub
   release (with generated notes and `SHA256SUMS`) once Linux and Windows have
   built and passed their signing checks. The macOS files are added to it when
   their build is done (`publish-macos`); until then Macs aren't offered the
   update, and `sai-assist-macos.zip` is the last release's. If the macOS build
   fails, the release stays up without it: `gh run rerun <id> --failed` adds it.
   The same tag sends the phone app to TestFlight ([Phone app](#phone-app-ios));
   the desktop release never waits for it.

A manual run (Actions → release → Run workflow) builds and signs everything but
doesn't publish. Use it to try the pipeline. `platforms` picks a subset
(`linux,windows,macos,ios`). `store_upload` (off by default) sends the iOS build
to TestFlight, which is as good as releasing it: the build gets a `shorebird/ios`
tag, so patches target it and `submit.yml`'s hourly reconcile sends it to App
Store review. So it's honoured only on `main` (and tags); elsewhere the run warns
and only exports:

```sh
gh workflow run release.yml -f platforms=ios -f store_upload=false
```

## What gets built

| Platform | Assets | Signing |
| --- | --- | --- |
| Linux x86_64 | `sai-rs-<v>-x86_64.AppImage`, `sai-rs-<v>-linux-x86_64.tar.gz`, debug info `sai-rs-<v>-linux-x86_64-debug.tar.gz` | none |
| Linux x86_64 (Flatpak) | `sai-rs-<v>-x86_64.flatpak` (single-file bundle, `io.github.darkharasho.SaiRs`; updated by `flatpak update`, not the in-app updater) | none |
| Windows x86_64 | `sai-rs-<v>-windows-x86_64.zip` (the updater's source), `sai-rs-<v>-windows-x86_64-setup.exe` (per-user Inno Setup installer, `packaging/windows/sai-rs.iss`) | Azure Artifact Signing (`darkharasho-signing` / `public-trust`), exe and installer |
| macOS (Apple silicon only) | `sai-rs-<v>-macos-arm64.dmg`, `sai-rs-<v>-macos-universal.zip` (the name every updater looks for) | Developer ID, notarized and stapled |
| sai-assist (helper app) | `sai-assist-windows.exe` (signed like sai-rs.exe; also as `sai-assist-<v>-windows-x86_64.exe`), `sai-assist-linux.AppImage`, `sai-assist-macos.zip` (signed, notarized); fixed names for `releases/latest/download/` links | as above |

The in-app updater only considers assets named `sai-rs-*`, so the sai-assist files never get picked up as sai-rs updates.
Versions before 0.5.5 only looked at the ending (`-x86_64.AppImage`, `-macos-universal.zip`…), so no other asset may end like that; the publish job checks.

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

With `[update] auto` on, a computer nobody is using does this by itself: it
looks every hour, installs, and restarts once no chat, terminal command or
unsaved file is in the way and sai-rs hasn't been used for 10 minutes. A paired
computer can also ask for it (Settings › Devices, UPDATE). See
`docs/superpowers/specs/2026-12-25-auto-update-design.md`. To try it, a debug
build takes `SAI_RS_IDLE_SECS=5` along with `SAI_RS_UPDATE_FROM`.

To try the updater against the latest release, run a build with
`SAI_RS_UPDATE_FROM=0.0.1`. It then treats itself as 0.0.1.

## Phone app (iOS)

The phone app (`mobile/`, bundle id `com.project96.sairs`, its own App Store
listing) ships with the desktop: one `v*` tag, one version. It follows the
release-sync model of darkharasho's other phone apps (FamChat is the reference):
a store build for native changes, Shorebird patches for Dart-only ones, and the
App Store catching up on its own.

- **Release** (`release.yml`, job `ios`, on the `xcode-27` image). Flutter
  3.47.9 (a version Shorebird supports; `mobile.yml` tests with the same), Rust
  from `rust-toolchain.toml` (cargokit reads `CARGOKIT_TOOLCHAIN`).
  - `shorebird release ios --no-codesign`, with `--build-name` from the tag and
    `--build-number` = minutes since the Unix epoch (plus the re-run attempt
    minus one, so a re-run gets a new number).
  - The archive is ad-hoc signed, then Xcode signs it for the App Store at
    export (`xcodebuild -exportArchive -allowProvisioningUpdates`, automatic
    signing with the App Store Connect API key: Xcode makes the distribution
    certificate and profile) and uploads it to TestFlight.
  - Only an ad-hoc signed IPA (no App Store Connect setup yet) becomes the
    `ios` workflow artifact (kept 7 days). An App Store signed IPA is never
    uploaded as an artifact: its profile and signature carry the account
    holder's name and the repo is public. The run only logs a status line.
  - `shorebird-shipped` tags the build `shorebird/ios/<version>+<build>` once
    TestFlight has it. Dry runs and failed uploads get no tag, so they're never
    patched.
  - `app-store-review` runs `scripts/asc-submit.py reconcile`: the build goes to
    review unless the App Store is already on it, or an older version that has
    to be reviewed is in flight (`scripts/review-required.sh`). A failure is a
    warning.
- **Patches** (`patch.yml`, manual): `gh workflow run patch.yml` patches the
  newest shipped release and, when older, the App Store's live version.
  `scripts/shorebird-native-check.sh` refuses first when anything a patch can't
  carry changed since that release: `crates/link*`, `Cargo.toml`/`Cargo.lock`
  apart from version-only changes (the phone app passes its own version to the
  lib, so a release's version bump doesn't count; a dependency bump does),
  `rust-toolchain.toml`, `mobile/rust_builder`,
  `mobile/ios`, `mobile/assets`, `mobile/pubspec.lock` (plugins),
  `mobile/pubspec.yaml` apart from its version, `mobile/shorebird.yaml` and the
  Flutter version. Those need a `v*` tag. `-f skip_native_check=true` leaves it
  to Shorebird's own native diff, for when only a desktop dependency moved
  `Cargo.lock`.
- **Review** (`submit.yml`): reconciles hourly, and by hand shows status or
  submits (`gh workflow run submit.yml -f reconcile=true`).

Desktop-only releases (the `desktop_release` input in FamChat) aren't wired up:
a desktop release is a full `v*` release here.

Until setup is done the iOS job degrades instead of failing, with a warning
saying what's missing:

| Missing | What happens |
| --- | --- |
| Shorebird `app_id` or `SHOREBIRD_TOKEN` | plain `flutter build ipa`: no patches can reach that build, and it isn't tagged |
| App Store Connect secrets | the IPA is only ad-hoc signed; no upload |
| the App Store Connect app record | ad-hoc signed IPA, no upload (`store-check.py`) |

### One-time setup (darkharasho)

Before the next `v*` tag can reach TestFlight:

1. **App Store Connect app record.** App Store Connect → Apps → + → New App:
   iOS, name `sai-rs`, bundle id `com.project96.sairs` (register it under
   Certificates, Identifiers & Profiles → Identifiers first if it isn't
   listed), any SKU. A new listing, separate from SAI's.
2. **Shorebird app.** Done on 2026-12-22: app `sai-rs` in the Famchat org,
   id in `mobile/shorebird.yaml`. Never change that id after a release:
   installed builds keep checking it.
3. **Repo secrets** (the same values as FamChat's):
   - `APP_STORE_CONNECT_KEY_ID`, `APP_STORE_CONNECT_ISSUER_ID`: App Store
     Connect → Users and Access → Integrations → App Store Connect API.
   - `APP_STORE_CONNECT_KEY`: the text of that key's `.p8` (an Admin key:
     cloud-managed distribution signing refuses App Manager keys).
   - `APPLE_TEAM_ID`: already set for the macOS build.
   - `SHOREBIRD_TOKEN`: a key on the Famchat org's "GitHub Actions" service
     account (role Developer: it can release and patch but not create apps),
     named "sai-rs repo secret SHOREBIRD_TOKEN". Shorebird console →
     Organization → Service accounts. It expires on 2027-12-22.

   All of these were set on 2026-12-22; the App Store Connect values are
   SAI's Admin key (`B5VCPCS23R`, in 1Password).

   Set each with `gh secret set <NAME> -R darkharasho/sai-rs` (it reads the
   value from stdin, so it never lands in shell history or logs).
4. Try it without uploading, from any branch:
   `gh workflow run release.yml --ref <branch> -f platforms=ios -f store_upload=false`
   archives and exports the app. Until the App Store Connect record and
   secrets exist it makes the ad-hoc `ios` artifact (kept 7 days); after that
   the App Store signed export only reports a status line. A run
   from `main` with `store_upload=true` uploads to TestFlight, gets a
   `shorebird/ios` tag, and the hourly reconcile then sends it to App Store
   review, so only do that with a build you'd ship.

### Device name

Paired desktops list the phone by its device name. Reading the name the user
gave the iPhone needs the
`com.apple.developer.device-information.user-assigned-device-name`
entitlement, which Apple grants on request (Certificates, Identifiers &
Profiles → the App ID → Additional Capabilities, after applying). Automatic
signing can't provision it until then, so the app doesn't claim it and
desktops see "iPhone". Once Apple approves it, add it to
`mobile/ios/Runner/Runner.entitlements` (the Runner target's
`CODE_SIGN_ENTITLEMENTS`); the release job signs with that file.

### Push notifications

`mobile/ios/Runner/Runner.entitlements` claims `aps-environment`
(`development`, as FamChat's: debug builds use the APNs sandbox and the App
Store export signs it as `production`). The App ID `com.project96.sairs`
needs the Push Notifications capability (Certificates, Identifiers &
Profiles → Identifiers → the App ID). Automatic signing at export normally
turns it on; if the export fails on a profile without push, enable it there
and run the release again. Notifications need the relay's APNs secrets too
(below).

Tests open the desktop's sealed fixture (`crates/link/fixtures/v1/push`)
with a Dart AES-GCM, not with the app's CryptoKit code in `AppDelegate.swift`
(it only builds on macOS). TODO: on a Mac or the first TestFlight build,
check that tapping a notification opens its chat.

## Secrets

| Secret | Source |
| --- | --- |
| `AZURE_TENANT_ID`, `AZURE_CLIENT_ID`, `AZURE_CLIENT_SECRET` | `~/.claude/templates/windows-signing/set-azure-signing-secrets.sh sai-rs` |
| `CSC_LINK` (base64 .p12), `CSC_KEY_PASSWORD` | Developer ID Application certificate, from 1Password |
| `APPLE_ID`, `APPLE_APP_SPECIFIC_PASSWORD`, `APPLE_TEAM_ID` | notarization credentials, from 1Password |
| `APP_STORE_CONNECT_KEY_ID`, `APP_STORE_CONNECT_ISSUER_ID`, `APP_STORE_CONNECT_KEY` | iOS: App Store Connect API key (Admin), same as FamChat's |
| `SHOREBIRD_TOKEN` | iOS: Shorebird API key, same as FamChat's |

The relay Worker (`relay/`, deployed with `npx wrangler deploy`, not by CI)
has its own Worker secrets for phone push: `APNS_KEY_ID`, `APNS_TEAM_ID` and
`APNS_KEY_P8`, from the 1Password item "APNs auth key XPT9Q7XBM2 (team
YMPSC6RQ4F, FamChat + SAI push)". Pipe the key in without printing it:
`op read 'op://<vault>/<item>/<file>' | npx wrangler secret put APNS_KEY_P8`.
Until all three are set, `POST /v1/push` answers `503 apns_not_configured`.
See `relay/README.md`.

The Windows verify step prints only the signature status. Never print the
certificate subject in logs or release notes. For the same reason the iOS
export writes Xcode's output (certificate and team names) to a file that is
never printed or uploaded; the log shows only a status line, or on failure the
`error:` lines through `scripts/redact-xcode-errors.sh`: signing errors are
withheld whole, others cut at their first quote or bracket (tested by
`scripts/redact-xcode-errors-test.sh` in `ci.yml`). Reproduce an export failure
locally to see the full message.
