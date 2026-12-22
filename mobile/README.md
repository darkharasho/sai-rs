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
`$SAI_LINK_MOBILE_LIB`.

After changing `crates/link-mobile/src/api.rs`, regenerate the glue
(`cargo install flutter_rust_bridge_codegen --version 2.13.0 --locked`
once; the version must match the crate's `flutter_rust_bridge`):

```sh
cd mobile && flutter_rust_bridge_codegen generate
```

After changing `crates/theme`:

```sh
cargo run -p sai-theme --example export-dart
```

iOS builds need macOS and Xcode; CI builds them.
