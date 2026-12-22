import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:sai_rs/link/device_info.dart';
import 'package:sai_rs/pairing/pair_screen.dart';

import '../pairing/pair_flow_test.dart' show submitCode;
import '../support/fake_link_api.dart';
import '../support/link_harness.dart';

void main() {
  test('kind_by_shortest_side', () {
    expect(deviceKindFor(const Size(390, 844)), 'phone');
    expect(deviceKindFor(const Size(844, 390)), 'phone');
    expect(deviceKindFor(const Size(599.9, 1000)), 'phone');
    expect(deviceKindFor(const Size(600, 960)), 'tablet');
    expect(deviceKindFor(const Size(1366, 1024)), 'tablet');
  });

  testWidgets('kind_is_tablet_on_wide_device', (tester) async {
    // An iPad in portrait: 820 x 1180 dp.
    useScreen(tester, const Size(820, 1180), ratio: 2);
    final api = FakeLinkApi();
    await tester.pumpWidget(linkApp(const PairScreen(), api: api));
    await tester.pumpAndSettle();
    await submitCode(tester, '482913557');
    expect(api.pairCalls.single.kind, 'tablet');
  });

  testWidgets('kind_is_phone_on_a_phone', (tester) async {
    usePhone(tester);
    final api = FakeLinkApi();
    await tester.pumpWidget(linkApp(const PairScreen(), api: api));
    await tester.pumpAndSettle();
    await submitCode(tester, '482913557');
    expect(api.pairCalls.single.kind, 'phone');
  });

  testWidgets('split_view_on_an_ipad_is_still_a_tablet', (tester) async {
    // Slide Over: a phone-wide window on an iPad display.
    useScreen(tester, const Size(1024, 1366), ratio: 2);
    tester.view.physicalSize = const Size(640, 2732);
    final api = FakeLinkApi();
    await tester.pumpWidget(linkApp(const PairScreen(), api: api));
    await tester.pumpAndSettle();
    await submitCode(tester, '482913557');
    expect(api.pairCalls.single.kind, 'tablet');
  });
}
