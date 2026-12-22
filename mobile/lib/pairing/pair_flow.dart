import 'dart:async';

import 'package:flutter/foundation.dart';

import '../link/lan_browser.dart';
import '../link/link_api.dart';
import '../link/machine_store.dart';

/// Where a pairing stands.
sealed class PairStep {
  const PairStep();
}

/// Choosing: scan the QR or type the code.
class PairStart extends PairStep {
  const PairStart();
}

class PairScanning extends PairStep {
  const PairScanning();
}

class PairTyping extends PairStep {
  const PairTyping();
}

/// Reaching the computer with the code.
class PairReaching extends PairStep {
  const PairReaching();
}

/// Compare [sas] with the computer's.
class PairConfirm extends PairStep {
  const PairConfirm(this.sas);
  final String sas;
}

/// Matches was tapped; waiting for the computer's owner to allow it.
class PairWaiting extends PairStep {
  const PairWaiting(this.sas);
  final String sas;
}

class PairDone extends PairStep {
  const PairDone(this.machine);
  final PairingInfo machine;
}

class PairFailed extends PairStep {
  const PairFailed(this.kind, [this.detail = '']);
  final LinkErrorKind kind;
  final String detail;
}

/// One pairing, start to finish. Cancelling at any point cancels the Rust
/// attempt, including one still being reached or waiting for Allow.
class PairFlow extends ValueNotifier<PairStep> {
  PairFlow({
    required this.api,
    required this.store,
    required this.lan,
    required this.onPaired,
  }) : super(const PairStart());

  final LinkApi api;
  final MachineStore store;
  final LanBrowser lan;

  /// Called after a pairing is stored.
  final FutureOr<void> Function(PairingInfo machine) onPaired;

  PairAttemptHandle? _attempt;

  /// Bumped by every cancel and new start: an answer for an older run is
  /// dropped (and its attempt cancelled).
  int _run = 0;

  void scan() => _reset(const PairScanning());
  void type() => _reset(const PairTyping());
  void restart() => _reset(const PairStart());

  /// The user gave up: cancel whatever is in flight and start over.
  void cancel() => _reset(const PairStart());

  void _reset(PairStep to) {
    _run++;
    _attempt?.cancel();
    _attempt = null;
    value = to;
  }

  /// Pair with the typed [code] as a device of [kind].
  Future<void> withCode(String code, {required String kind}) => _begin(
    (dev, name) =>
        api.pairCode(device: dev, code: code, name: name, kind: kind),
  );

  /// Pair from a scanned QR [uri]; Bonjour's address for that computer, if
  /// it has one, is tried first.
  Future<void> withQr(String uri, {required String kind}) =>
      _begin((dev, name) async {
        final id = Uri.tryParse(uri.replaceFirst('sai-link:1?', 'sai-link:/?'))
            ?.queryParameters['id'];
        final hint = id == null ? null : await lan.hintFor(id);
        return api.pairQr(
          device: dev,
          uri: uri,
          name: name,
          kind: kind,
          lanHint: hint,
        );
      });

  Future<void> _begin(
    Future<PairAttemptHandle> Function(Device dev, String name) start,
  ) async {
    _reset(const PairReaching());
    final run = _run;
    try {
      final dev = await store.device();
      final name = await store.name();
      final a = await start(dev, name);
      if (run != _run) {
        a.cancel();
        return;
      }
      _attempt = a;
      value = PairConfirm(a.sas);
    } on LinkError catch (e) {
      if (run == _run) value = _failed(e.kind, e.message);
    } catch (e) {
      if (run == _run) value = _failed(LinkErrorKind.other, '$e');
    }
  }

  /// The SAS matches: confirm and wait for the computer's Allow.
  Future<void> matches() async {
    final a = _attempt;
    final step = value;
    if (a == null || step is! PairConfirm) return;
    final run = _run;
    value = PairWaiting(step.sas);
    try {
      final info = await a.matches();
      if (run != _run) return;
      _attempt = null;
      value = PairDone(info);
      await onPaired(info);
    } on LinkError catch (e) {
      if (run != _run) return;
      _attempt = null;
      value = e.kind == LinkErrorKind.cancelled
          ? const PairStart()
          : _failed(e.kind, e.message);
    } catch (e) {
      if (run != _run) return;
      _attempt = null;
      value = _failed(LinkErrorKind.other, '$e');
    }
  }

  static PairFailed _failed(LinkErrorKind kind, String detail) {
    debugPrint('sai link: pairing failed (${kind.name}): $detail');
    return PairFailed(kind, detail);
  }

  @override
  void dispose() {
    _run++;
    _attempt?.cancel();
    _attempt = null;
    super.dispose();
  }
}
