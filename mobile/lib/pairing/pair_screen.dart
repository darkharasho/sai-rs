import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../kit/kit.dart';
import '../link/connections.dart';
import '../link/device_info.dart';
import '../link/link_api.dart';
import '../link/providers.dart';
import '../theme/sai_theme.dart';
import '../theme/tokens.g.dart';
import 'code_format.dart';
import 'pair_flow.dart';
import 'scanner.dart';

export 'scanner.dart' show QrScannerBuilder, qrScannerProvider;

/// What a failed pairing says.
String pairFailureText(PairFailed f) => switch (f.kind) {
  LinkErrorKind.badCode || LinkErrorKind.refused =>
    "That code didn't work. Start again on the computer to get a new one.",
  LinkErrorKind.timeout =>
    "The computer didn't answer in time. Start again on the computer to "
        'get a new one.',
  LinkErrorKind.network || LinkErrorKind.offline =>
    "Couldn't reach the computer. Check that both are online and try again.",
  // The detail is for the log, not the user.
  _ => "Pairing didn't work. Try again.",
};

/// Pair with a computer: scan its QR or type its code, compare the SAS,
/// then wait for the computer's Allow.
class PairScreen extends ConsumerStatefulWidget {
  const PairScreen({super.key, this.onDone});

  /// DONE on a screen that wasn't pushed (first run): leave pairing. A
  /// pushed screen pops instead; without either, DONE starts over.
  final VoidCallback? onDone;

  @override
  ConsumerState<PairScreen> createState() => _PairScreenState();
}

class _PairScreenState extends ConsumerState<PairScreen> {
  late final PairFlow _flow = PairFlow(
    api: ref.read(linkApiProvider),
    store: ref.read(machineStoreProvider),
    lan: ref.read(lanBrowserProvider),
    onPaired: (machine) {
      if (!mounted) return null;
      return ref.read(connectionsProvider.notifier).paired(machine);
    },
  );
  final _code = TextEditingController();

  @override
  void dispose() {
    _flow.dispose();
    _code.dispose();
    super.dispose();
  }

  void _submitCode() {
    final digits = PairingCodeFormatter.digitsOf(_code.text);
    if (digits.length != PairingCodeFormatter.length) return;
    _flow.withCode(digits, kind: deviceKindOf(context));
  }

  void _done() {
    if (!Navigator.of(context).canPop()) {
      if (widget.onDone case final done?) return done();
      _flow.restart();
      return;
    }
    Navigator.of(context).pop();
  }

  @override
  Widget build(BuildContext context) {
    final t = SaiTheme.of(context);
    return SafeArea(
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          SizedBox(
            height: t.type.row + SaiSpace.s,
            child: Padding(
              padding: const EdgeInsets.symmetric(horizontal: SaiSpace.m),
              child: Row(
                children: [
                  SaiLabel('02/', color: t.colors.accent),
                  const SizedBox(width: SaiSpace.xs),
                  const Expanded(child: SaiLabel('pair a computer')),
                  if (Navigator.of(context).canPop())
                    SaiPressable(
                      label: 'Close',
                      onTap: () => Navigator.of(context).maybePop(),
                      builder: (context, pressed) => SaiLabel(
                        'close',
                        color: pressed ? t.colors.fg : t.colors.muted,
                      ),
                    ),
                ],
              ),
            ),
          ),
          const Hairline(),
          Expanded(
            child: ValueListenableBuilder<PairStep>(
              valueListenable: _flow,
              builder: (context, step, _) => SingleChildScrollView(
                padding: const EdgeInsets.all(SaiSpace.m),
                child: ConstrainedBox(
                  constraints: BoxConstraints(maxWidth: t.type.measure),
                  child: _step(context, step),
                ),
              ),
            ),
          ),
        ],
      ),
    );
  }

  Widget _step(BuildContext context, PairStep step) {
    final t = SaiTheme.of(context);
    final muted = t.prose.copyWith(color: t.colors.muted);
    final scanner = ref.watch(qrScannerProvider);
    return switch (step) {
      PairStart() => _Stack([
        Text(
          'On the computer, open Settings › Devices and choose Pair a device.',
          style: muted,
        ),
        if (scanner != null)
          SaiButton(
            label: 'scan the qr code',
            expand: true,
            onPressed: _flow.scan,
          ),
        SaiButton(
          label: 'type the code',
          tone: scanner == null ? SaiTone.primary : SaiTone.ghost,
          expand: true,
          onPressed: () {
            _code.clear();
            _flow.type();
          },
        ),
      ]),
      PairScanning() => _Stack([
        AspectRatio(
          aspectRatio: 1,
          child: DecoratedBox(
            decoration: BoxDecoration(
              border: Border.all(color: t.colors.line),
              borderRadius: BorderRadius.circular(SaiSpace.radius),
            ),
            child: ClipRRect(
              borderRadius: BorderRadius.circular(SaiSpace.radius),
              child: scanner == null
                  ? const SizedBox.shrink()
                  : scanner(
                      context,
                      (uri) => _flow.withQr(uri, kind: deviceKindOf(context)),
                    ),
            ),
          ),
        ),
        Text('Point the camera at the code on the computer.', style: muted),
        SaiButton(
          label: 'type the code instead',
          tone: SaiTone.ghost,
          expand: true,
          onPressed: () {
            _code.clear();
            _flow.type();
          },
        ),
      ]),
      PairTyping() => _Stack([
        const SaiLabel('pairing code'),
        SaiTextField(
          controller: _code,
          autofocus: true,
          placeholder: '000 000 000',
          keyboardType: TextInputType.number,
          textInputAction: TextInputAction.done,
          autocorrect: false,
          inputFormatters: const [PairingCodeFormatter()],
          onSubmitted: (_) => _submitCode(),
        ),
        Text('The 9 digits next to the QR code on the computer.', style: muted),
        ListenableBuilder(
          listenable: _code,
          builder: (context, _) => SaiButton(
            label: 'continue',
            expand: true,
            onPressed:
                PairingCodeFormatter.digitsOf(_code.text).length ==
                    PairingCodeFormatter.length
                ? _submitCode
                : null,
          ),
        ),
        SaiButton(
          label: 'back',
          tone: SaiTone.ghost,
          expand: true,
          onPressed: _flow.restart,
        ),
      ]),
      PairReaching() => _Stack([
        Text('Reaching the computer…', style: t.body),
        SaiButton(
          label: 'cancel',
          tone: SaiTone.ghost,
          expand: true,
          onPressed: _flow.cancel,
        ),
      ]),
      PairConfirm(:final sas) => _Stack([
        Text('Check that sai-rs shows', style: t.body),
        _Sas(sas),
        SaiButton(
          label: 'matches',
          expand: true,
          haptic: true,
          onPressed: _flow.matches,
        ),
        SaiButton(
          label: 'cancel',
          tone: SaiTone.ghost,
          expand: true,
          onPressed: _flow.cancel,
        ),
      ]),
      PairWaiting(:final sas) => _Stack([
        _Sas(sas, color: t.colors.muted),
        Text('Now choose Allow on the computer.', style: t.body),
        SaiButton(
          label: 'cancel',
          tone: SaiTone.ghost,
          expand: true,
          onPressed: _flow.cancel,
        ),
      ]),
      PairDone(:final machine) => _Stack([
        Text('Paired with ${machine.name}.', style: t.body),
        SaiButton(label: 'done', expand: true, onPressed: _done),
      ]),
      final PairFailed f => _Stack([
        Text(pairFailureText(f), style: t.body.copyWith(color: t.colors.red)),
        SaiButton(label: 'start again', expand: true, onPressed: _flow.restart),
      ]),
    };
  }
}

/// Children spaced by `m`.
class _Stack extends StatelessWidget {
  const _Stack(this.children);

  final List<Widget> children;

  @override
  Widget build(BuildContext context) => Column(
    crossAxisAlignment: CrossAxisAlignment.stretch,
    children: [
      for (final (i, c) in children.indexed) ...[
        if (i > 0) const SizedBox(height: SaiSpace.m),
        c,
      ],
    ],
  );
}

/// The short authentication string, large in mono.
class _Sas extends StatelessWidget {
  const _Sas(this.sas, {this.color});

  final String sas;
  final Color? color;

  @override
  Widget build(BuildContext context) {
    final t = SaiTheme.of(context);
    return Text(
      sas,
      textAlign: TextAlign.center,
      style: t.title.copyWith(
        fontSize: t.type.lg * 2,
        height: SaiFonts.monoLineEm,
        letterSpacing: SaiSpace.xs,
        color: color ?? t.colors.accent,
      ),
    );
  }
}
