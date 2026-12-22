import 'dart:async';

import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:sai_rs/link/connections.dart';
import 'package:sai_rs/link/lan_browser.dart';
import 'package:sai_rs/link/link_api.dart';
import 'package:sai_rs/pairing/pair_screen.dart';

import '../support/fake_link_api.dart';
import '../support/link_harness.dart';

/// Opens the type-a-code step and enters [digits].
Future<void> typeCode(WidgetTester tester, String digits) async {
  await tester.tap(find.text('TYPE THE CODE'));
  await tester.pumpAndSettle();
  await tester.enterText(find.byType(EditableText), digits);
  await tester.pump();
}

Future<void> submitCode(WidgetTester tester, String digits) async {
  await typeCode(tester, digits);
  await tester.tap(find.text('CONTINUE'));
  await tester.pumpAndSettle();
}

const wrongCode =
    "That code didn't work. Start again on the computer to get a new one.";

void main() {
  testWidgets('pair_flow_shows_sas_then_success', (tester) async {
    final api = FakeLinkApi();
    final attempt = FakePairAttempt(sas: 'K7Q2MX');
    api.nextAttempt = attempt;
    usePhone(tester);
    await tester.pumpWidget(linkApp(const PairScreen(), api: api));
    await tester.pumpAndSettle();

    await typeCode(tester, '482913557');
    // Grouped as the computer shows it.
    expect(find.text('482 913 557'), findsOneWidget);
    await tester.tap(find.text('CONTINUE'));
    await tester.pumpAndSettle();

    final call = api.pairCalls.single;
    expect(call.code, '482913557');
    expect(call.name, 'Test Phone');
    expect(call.kind, 'phone');

    expect(find.text('Check that sai-rs shows'), findsOneWidget);
    expect(find.text('K7Q2MX'), findsOneWidget);
    expect(find.text('MATCHES'), findsOneWidget);
    expect(find.text('CANCEL'), findsOneWidget);

    await tester.tap(find.text('MATCHES'));
    await tester.pump();
    expect(attempt.matchesCalls, 1);
    expect(find.textContaining('Allow'), findsOneWidget);

    attempt.allow(FakeLinkApi.machine('d1', 'workstation'));
    await tester.pumpAndSettle();
    expect(find.text('Paired with workstation.'), findsOneWidget);

    // The new computer joins the connections and is connected.
    final container = ProviderScope.containerOf(
      tester.element(find.byType(PairScreen)),
    );
    await tester.pumpAndSettle();
    final conns = container.read(connectionsProvider);
    expect(conns.machines.map((m) => m.machine.name), ['workstation']);
    expect(api.connectCalls.map((c) => c.desktopId), ['d1']);
    expect(conns.of('d1')!.state, ConnState.lan);
  });

  testWidgets('wrong_code_shows_message', (tester) async {
    // The desktop turns it down after Matches (how a wrong code ends).
    final api = FakeLinkApi()
      ..nextAttempt = FakePairAttempt(
        error: const LinkError(LinkErrorKind.refused),
      );
    await tester.pumpWidget(linkApp(const PairScreen(), api: api));
    await tester.pumpAndSettle();
    await submitCode(tester, '111 222 333');
    await tester.tap(find.text('MATCHES'));
    await tester.pumpAndSettle();
    expect(find.text(wrongCode), findsOneWidget);
    expect(api.paired, isEmpty);

    // No room for the code on the relay: the same message, no SAS.
    api.pairError = const LinkError(LinkErrorKind.badCode);
    await tester.tap(find.text('START AGAIN'));
    await tester.pumpAndSettle();
    await submitCode(tester, '999888777');
    expect(find.text('Check that sai-rs shows'), findsNothing);
    expect(find.text(wrongCode), findsOneWidget);

    // A network failure says so instead.
    api.pairError = const LinkError(LinkErrorKind.network);
    await tester.tap(find.text('START AGAIN'));
    await tester.pumpAndSettle();
    await submitCode(tester, '999888777');
    expect(find.text(wrongCode), findsNothing);
    expect(find.textContaining("Couldn't reach"), findsOneWidget);
  });

  testWidgets('cancel_calls_cancel', (tester) async {
    final api = FakeLinkApi();
    final attempt = FakePairAttempt();
    api.nextAttempt = attempt;
    await tester.pumpWidget(linkApp(const PairScreen(), api: api));
    await tester.pumpAndSettle();
    await submitCode(tester, '482913557');

    // Waiting for the computer's Allow: Cancel stops the waiting matches.
    await tester.tap(find.text('MATCHES'));
    await tester.pump();
    expect(find.text('CANCEL'), findsOneWidget);
    await tester.tap(find.text('CANCEL'));
    await tester.pumpAndSettle();
    expect(attempt.cancelled, isTrue);
    expect(find.text(wrongCode), findsNothing);
    expect(api.paired, isEmpty);
    // Back at the start.
    expect(find.text('TYPE THE CODE'), findsOneWidget);

    // Cancel on the SAS step too.
    final second = FakePairAttempt();
    api.nextAttempt = second;
    await submitCode(tester, '482913557');
    await tester.tap(find.text('CANCEL'));
    await tester.pumpAndSettle();
    expect(second.cancelled, isTrue);
    expect(second.matchesCalls, 0);
  });

  testWidgets('cancel_while_reaching_cancels_the_late_attempt', (tester) async {
    final api = FakeLinkApi();
    final attempt = FakePairAttempt();
    api
      ..nextAttempt = attempt
      ..pairGate = Completer();
    await tester.pumpWidget(linkApp(const PairScreen(), api: api));
    await tester.pumpAndSettle();
    await submitCode(tester, '482913557');
    await tester.tap(find.text('CANCEL'));
    await tester.pumpAndSettle();
    api.pairGate!.complete();
    await tester.pumpAndSettle();
    expect(attempt.cancelled, isTrue);
    expect(find.text('Check that sai-rs shows'), findsNothing);
  });

  testWidgets('continue_needs_nine_digits', (tester) async {
    final api = FakeLinkApi();
    await tester.pumpWidget(linkApp(const PairScreen(), api: api));
    await tester.pumpAndSettle();
    await typeCode(tester, '12a34-5678 9999');
    // Digits only, at most nine.
    expect(find.text('123 456 789'), findsOneWidget);
    await tester.enterText(find.byType(EditableText), '1234');
    await tester.pump();
    expect(find.text('123 4'), findsOneWidget);
    await tester.tap(find.text('CONTINUE'));
    await tester.pumpAndSettle();
    expect(api.pairCalls, isEmpty);
  });

  testWidgets('pushed_screen_closes_and_done_returns', (tester) async {
    final api = FakeLinkApi()
      ..nextAttempt = FakePairAttempt(result: FakeLinkApi.machine('d1', 'ws'));
    await tester.pumpWidget(
      linkApp(
        Builder(
          builder: (context) => GestureDetector(
            onTap: () => Navigator.of(context).push(
              PageRouteBuilder<void>(
                pageBuilder: (_, _, _) => const PairScreen(),
              ),
            ),
            child: const Text('home'),
          ),
        ),
        api: api,
      ),
    );
    await tester.tap(find.text('home'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('CLOSE'));
    await tester.pumpAndSettle();
    expect(find.byType(PairScreen), findsNothing);

    await tester.tap(find.text('home'));
    await tester.pumpAndSettle();
    await submitCode(tester, '482913557');
    await tester.tap(find.text('MATCHES'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('DONE'));
    await tester.pumpAndSettle();
    expect(find.byType(PairScreen), findsNothing);
    expect(find.text('home'), findsOneWidget);
  });

  testWidgets('timeout_says_so', (tester) async {
    final api = FakeLinkApi()
      ..nextAttempt = FakePairAttempt(
        error: const LinkError(LinkErrorKind.timeout),
      );
    await tester.pumpWidget(linkApp(const PairScreen(), api: api));
    await tester.pumpAndSettle();
    await submitCode(tester, '482913557');
    await tester.tap(find.text('MATCHES'));
    await tester.pumpAndSettle();
    expect(
      find.text(
        "The computer didn't answer in time. Start again on the computer "
        'to get a new one.',
      ),
      findsOneWidget,
    );
  });

  testWidgets('unknown_errors_stay_generic', (tester) async {
    final api = FakeLinkApi()
      ..pairError = const LinkError(LinkErrorKind.other, 'boom: secret detail');
    await tester.pumpWidget(linkApp(const PairScreen(), api: api));
    await tester.pumpAndSettle();
    await submitCode(tester, '482913557');
    expect(find.text("Pairing didn't work. Try again."), findsOneWidget);
    expect(find.textContaining('secret detail'), findsNothing);
  });

  testWidgets('qr_pairing_uses_the_bonjour_hint', (tester) async {
    final api = FakeLinkApi();
    await tester.pumpWidget(
      linkApp(
        const PairScreen(),
        api: api,
        lan: const _OneHint('x', '192.168.1.20:7777'),
        overrides: [
          qrScannerProvider.overrideWithValue(
            (context, onCode) => _ScanAtOnce(onCode),
          ),
        ],
      ),
    );
    await tester.pumpAndSettle();
    await tester.tap(find.text('SCAN THE QR CODE'));
    await tester.pumpAndSettle();
    expect(api.pairCalls.single.uri, 'sai-link:1?id=x');
    expect(api.pairCalls.single.lanHint, '192.168.1.20:7777');
  });

  testWidgets('scanned_qr_pairs_with_the_uri', (tester) async {
    final api = FakeLinkApi()
      ..nextAttempt = FakePairAttempt(
        result: FakeLinkApi.machine('d2', 'laptop'),
      );
    await tester.pumpWidget(
      linkApp(
        const PairScreen(),
        api: api,
        overrides: [
          qrScannerProvider.overrideWithValue(
            (context, onCode) => _ScanAtOnce(onCode),
          ),
        ],
      ),
    );
    await tester.pumpAndSettle();
    await tester.tap(find.text('SCAN THE QR CODE'));
    await tester.pumpAndSettle();
    expect(api.pairCalls.single.uri, 'sai-link:1?id=x');
    await tester.tap(find.text('MATCHES'));
    await tester.pumpAndSettle();
    expect(find.text('Paired with laptop.'), findsOneWidget);
  });
}

class _OneHint implements LanBrowser {
  const _OneHint(this.id, this.hint);

  final String id;
  final String hint;

  @override
  Future<String?> hintFor(String desktopId) async =>
      desktopId == id ? hint : null;

  @override
  void start() {}

  @override
  void stop() {}
}

class _ScanAtOnce extends StatefulWidget {
  const _ScanAtOnce(this.onCode);

  final void Function(String) onCode;

  @override
  State<_ScanAtOnce> createState() => _ScanAtOnceState();
}

class _ScanAtOnceState extends State<_ScanAtOnce> {
  @override
  void initState() {
    super.initState();
    Future.microtask(() => widget.onCode('sai-link:1?id=x'));
  }

  @override
  Widget build(BuildContext context) => const SizedBox.expand();
}
