import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_riverpod/misc.dart' show Override;
import 'package:flutter_test/flutter_test.dart';
import 'package:sai_rs/app.dart';
import 'package:sai_rs/files/unsent_store.dart';
import 'package:sai_rs/layout/sections.dart';
import 'package:sai_rs/link/lan_browser.dart';
import 'package:sai_rs/link/providers.dart';
import 'package:sai_rs/link/secure_kv.dart';

import 'fake_link_api.dart';

/// The provider overrides that put [api] under the app: an in-memory
/// keychain, a fixed pairings dir and device name, and no Bonjour.
List<Override> linkOverrides(
  FakeLinkApi api, {
  SecureKv? kv,
  LanBrowser lan = const NoLanBrowser(),
  String deviceName = 'Test Phone',
  UiPrefs? prefs,
  UnsentStore? unsent,
}) => [
  uiPrefsProvider.overrideWithValue(prefs ?? MemoryUiPrefs()),
  unsentStoreProvider.overrideWithValue(unsent ?? MemoryUnsentStore()),
  linkApiProvider.overrideWithValue(api),
  secureKvProvider.overrideWithValue(kv ?? MemorySecureKv()),
  pairingsDirProvider.overrideWithValue(() async => '/fake/pairings'),
  deviceNameProvider.overrideWithValue(() async => deviceName),
  lanBrowserProvider.overrideWithValue(lan),
];

/// [home] in the real app shell (navigator, theme) over [api].
Widget linkApp(
  Widget home, {
  required FakeLinkApi api,
  SecureKv? kv,
  LanBrowser lan = const NoLanBrowser(),
  List<Override> overrides = const [],
  UiPrefs? prefs,
  UnsentStore? unsent,
}) => ProviderScope(
  overrides: [
    ...linkOverrides(api, kv: kv, lan: lan, prefs: prefs, unsent: unsent),
    ...overrides,
  ],
  child: SaiApp(home: home),
);

/// A container over [api] for unit tests of the providers.
ProviderContainer linkContainer(FakeLinkApi api, {SecureKv? kv}) =>
    ProviderContainer(overrides: linkOverrides(api, kv: kv));

/// Make the test view (and its display) a device of [logical] dp at
/// [ratio], reset after the test.
void useScreen(WidgetTester tester, Size logical, {double ratio = 3}) {
  tester.view.devicePixelRatio = ratio;
  tester.view.physicalSize = logical * ratio;
  tester.view.display.size = logical * ratio;
  addTearDown(tester.view.reset);
  addTearDown(tester.view.display.reset);
}

/// An iPhone 15 (390 x 844 dp).
void usePhone(WidgetTester tester) => useScreen(tester, const Size(390, 844));
