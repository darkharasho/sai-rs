# sai-rs mobile

The phone app (iOS, plus a Linux desktop target for local runs and tests).
Flutter, with no Material or Cupertino visuals: the root is a `WidgetsApp`
and the UI is the app's own kit in sai-rs style. sai link's device side is
Rust (`crates/link-mobile`), reached through flutter_rust_bridge 2.

## Layout

- `lib/theme/tokens.g.dart`: generated from `crates/theme` by
  `cargo run -p sai-theme --example export-dart`. Colours, spacing, the
  type scale and syntax colours come only from here. Don't edit it.
- `lib/theme/sai_theme.dart`: `SaiTheme` / `SaiThemeData` (palette, type
  scale and text roles) for the widget tree.
- `lib/kit/`: the widget kit (`SaiLabel`, `Hairline`, `SaiButton`,
  `SaiChip`, `SaiRow`, `SaiSheet`, `KeycapHint`, `SaiTextField`).
- `lib/link/`: sai link for the app.
  - `link_api.dart`: `LinkApi` / `LinkHandle` / `PairAttemptHandle` over
    the FFI (`FfiLinkApi`), and `LinkError` with a `LinkErrorKind` read
    from Rust's `[kind] message` errors. Use these, not `lib/src/rust`.
  - `machine_store.dart`: the identity key (made once, kept in the
    Keychain as `sai.identity`) and the paired computers.
  - `connections.dart`: `connectionsProvider`, one link per paired
    computer with its state, and `LinkLifecycle` (connect on start and
    resume, close 30 s after going to the background).
  - `lan_browser.dart`: Bonjour (`_sai-link._tcp`, TXT `id`) for LAN
    hints.
- `lib/pairing/`: scan the QR, type the code, compare the SAS.
- `lib/layout/`: the shell. `SaiScaffold` picks compact (< 600 dp),
  medium (600–1023) or expanded (≥ 1024) by window width and keeps
  content off a fold or hinge (`MediaQuery.displayFeatures`). Navigation
  is `shellProvider` (machine, project, chat, view, file, canvas). Views
  plug in through `viewSlotsProvider` (`ViewSlot`: `content` and an
  optional `list`). ⌘N, ⌘K and ⌘1–3 with a ⌘-hold overlay.
- `lib/chat/`: the chat. `transcript.dart` folds `ChatEvent`s exactly as
  the desktop's `Transcript::apply` (checked against
  `crates/link/fixtures/v1/fold`); `chat_data.dart` is the `chat/<id>`
  subscription, paging and ops; `chat_screen.dart`, `cards.dart` and
  `markdown.dart` draw it with the kit (Markdown via `package:markdown`).
- `lib/files/`: files and canvases. `buffer_text.dart` keeps a file as
  lines with UTF-8 line starts so `buffer/...` byte-range edits apply
  without rescanning; `editor_view.dart` is the read-only editor (a
  `CustomPainter` over the lines in view, spans fetched per 400-line
  chunk); `files_data.dart` has the tree (`fs.list`), buffer and canvas
  providers; `files_slots.dart` plugs them into the shell.
- `lib/inbox/`: the inbox (each computer's `workspaces` and `notify`,
  pending approvals and questions first) and the machines screen.
- `test/goldens/`: the three layouts, rendered on Linux with the bundled
  fonts (`flutter test --update-goldens test/goldens` to redo them).
- `lib/src/rust/`: generated Dart side of the FFI. Don't edit it.
- `rust_builder/`: a Flutter FFI plugin that builds `crates/link-mobile`
  with cargokit (a static lib on iOS, a shared lib on Linux).
  `cargokit/` is vendored from `flutter_rust_bridge_codegen integrate`,
  with one patch: library files are named after the package with `-`
  turned into `_`.
- `flutter_rust_bridge.yaml`: codegen config. The Rust crate is the
  workspace's `crates/link-mobile`; there is no `rust/` folder here.
- `assets/fonts/`: copies of the repo's `assets/fonts` (pubspec can't
  bundle files outside `mobile/`). CI checks they match.

## Build and test

Linux runs happen in the `fedora44-build` distrobox (GTK, clang, CMake and
Ninja are there). Keep cargo at four jobs.

```sh
cargo build -p sai-link-mobile -j 4   # the FFI tests load target/debug/libsai_link_mobile.so
cd mobile
flutter analyze
flutter test
CARGO_BUILD_JOBS=4 flutter run -d linux
```

The tests find the Rust lib in `$CARGO_TARGET_DIR` or `../target`, or at
`$SAI_LINK_MOBILE_LIB`. Widget tests use `test/support/fake_link_api.dart`
(scripted requests, topics and pairing) through
`test/support/link_harness.dart`.

The Linux build keeps its identity key in a private file (a headless
session has no keyring) and its pairings in the app support dir;
`SAI_MOBILE_DATA=<dir>` moves both to a scratch dir, and `SAI_LINK_RELAY`
picks the relay. Bonjour goes through avahi on the system bus: inside the
distrobox, pass `DBUS_SYSTEM_BUS_ADDRESS=unix:path=/run/host/run/dbus/system_bus_socket`
(the browse never sees anything there, though; run the bundle on the
host for LAN discovery).

After changing `crates/link-mobile/src/api.rs`, regenerate the glue
(`cargo install flutter_rust_bridge_codegen --version 2.13.0 --locked`
once; the version must match the crate's `flutter_rust_bridge`):

```sh
cd mobile && flutter_rust_bridge_codegen generate && cargo fmt -p sai-link-mobile
```

CI (`mobile.yml`) regenerates it the same way and fails if the committed
glue differs.

After changing `crates/theme`:

```sh
cargo run -p sai-theme --example export-dart
```

iOS builds need macOS and Xcode; CI builds them.
