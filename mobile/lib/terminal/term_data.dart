import 'dart:async';
import 'dart:convert';
import 'dart:isolate';

import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../chat/chat_data.dart' show ProjectKey, errorText;
import '../link/connections.dart';
import '../link/link_api.dart';
import 'term_model.dart';

bool _online(MachineConnection? m) =>
    m != null && (m.state == ConnState.lan || m.state == ConnState.relay);

// ---------------------------------------------------------------------------
// The list.

/// A terminal as `term.list` gives it.
@immutable
class TermInfo {
  const TermInfo(this.id, this.title, {this.desktop = false});

  final String id;
  final String title;

  /// One of the desktop's own terminal tabs (else a device made it).
  final bool desktop;

  /// The shell exited (the desktop puts it in the title).
  bool get exited => title.endsWith(' (exited)');
}

@immutable
class TermListState {
  const TermListState({this.terminals, this.loading = false, this.error});

  /// Null until listed.
  final List<TermInfo>? terminals;
  final bool loading;
  final String? error;
}

/// A project's terminals (`term.list`), listed again whenever the list
/// is shown, plus starting and closing them.
class TermList extends Notifier<TermListState> {
  TermList(this.key);

  final ProjectKey key;

  double scrollOffset = 0;

  @override
  TermListState build() {
    ref.listen(connectionsProvider.select((c) => c.of(key.machineId)?.link), (
      prev,
      next,
    ) {
      if (next != null && !identical(prev, next)) unawaited(refresh());
    });
    return const TermListState();
  }

  LinkHandle? get _link =>
      ref.read(connectionsProvider).of(key.machineId)?.link;

  Future<void> refresh() async {
    if (state.loading) return;
    final old = state.terminals;
    final link = _link;
    if (link == null) {
      state = TermListState(
        terminals: old,
        error: "Can't reach the computer right now.",
      );
      return;
    }
    state = TermListState(terminals: old, loading: true);
    try {
      final r = await link.call('term.list', {'root': key.project});
      final out = <TermInfo>[];
      if (r is List) {
        for (final t in r) {
          if (t is Map && t['id'] is String) {
            out.add(
              TermInfo(
                t['id'] as String,
                t['title'] is String ? t['title'] as String : 'Terminal',
                desktop: t['owner'] == 'desktop',
              ),
            );
          }
        }
      }
      if (ref.mounted) state = TermListState(terminals: out);
    } catch (e) {
      if (ref.mounted) {
        state = TermListState(terminals: old, error: errorText(e));
      }
    }
  }

  /// Start a terminal of [cols] by [rows] cells in the project; its id.
  Future<String> create(int cols, int rows) async {
    final link = _link;
    if (link == null) {
      throw const LinkError(LinkErrorKind.offline, 'not connected');
    }
    final r = await link.call('term.create', {
      'root': key.project,
      'cols': cols.clamp(2, 400),
      'rows': rows.clamp(2, 200),
    });
    final id = r is Map ? r['id'] : null;
    if (id is! String) {
      throw const LinkError(LinkErrorKind.failed, 'no terminal id');
    }
    unawaited(refresh());
    return id;
  }

  Future<String>? _creating;

  /// [create], once: a layout change while it's under way gets the same
  /// terminal rather than a second one.
  Future<String> createOnce(int cols, int rows) =>
      _creating ??= create(cols, rows).whenComplete(() => _creating = null);

  /// End a device's terminal (exited or not).
  Future<String?> close(String id) async {
    final link = _link;
    try {
      if (link == null) {
        throw const LinkError(LinkErrorKind.offline, 'not connected');
      }
      await link.call('term.close', {'id': id});
      if (!ref.mounted) return null;
      final list = state.terminals;
      if (list != null) {
        state = TermListState(
          terminals: [
            for (final t in list)
              if (t.id != id) t,
          ],
        );
      }
      unawaited(refresh());
      return null;
    } catch (e) {
      return errorText(e);
    }
  }
}

final termListProvider =
    NotifierProvider.family<TermList, TermListState, ProjectKey>(TermList.new);

// ---------------------------------------------------------------------------
// One terminal.

/// A terminal on a computer.
@immutable
class TermKey {
  const TermKey(this.machineId, this.id);

  final String machineId;
  final String id;

  String get topic => 'term/$id';

  @override
  bool operator ==(Object other) =>
      other is TermKey && other.machineId == machineId && other.id == id;

  @override
  int get hashCode => Object.hash(machineId, id);
}

/// What the terminal's chrome shows. Changes rarely: the grid itself is
/// in [TermController.screen], which doesn't go through here.
@immutable
class TermStatus {
  const TermStatus({
    this.loaded = false,
    this.lost = false,
    this.offline = false,
    this.error,
    this.note,
    this.title = 'Terminal',
    this.desktop = false,
    this.exited = false,
    this.closed = false,
    this.cols = 0,
    this.rows = 0,
  });

  final bool loaded;
  final bool lost;
  final bool offline;

  /// The terminal can't be shown (gone, or an older computer).
  final String? error;

  /// A passing problem (typing or a resize failed).
  final String? note;
  final String title;
  final bool desktop;
  final bool exited;
  final bool closed;
  final int cols;
  final int rows;

  bool get reconnecting => loaded && !closed && (lost || offline);

  TermStatus copyWith({
    bool? loaded,
    bool? lost,
    bool? offline,
    String? Function()? error,
    String? Function()? note,
    String? title,
    bool? desktop,
    bool? exited,
    bool? closed,
    int? cols,
    int? rows,
  }) => TermStatus(
    loaded: loaded ?? this.loaded,
    lost: lost ?? this.lost,
    offline: offline ?? this.offline,
    error: error != null ? error() : this.error,
    note: note != null ? note() : this.note,
    title: title ?? this.title,
    desktop: desktop ?? this.desktop,
    exited: exited ?? this.exited,
    closed: closed ?? this.closed,
    cols: cols ?? this.cols,
    rows: rows ?? this.rows,
  );

  @override
  bool operator ==(Object other) =>
      other is TermStatus &&
      other.loaded == loaded &&
      other.lost == lost &&
      other.offline == offline &&
      other.error == error &&
      other.note == note &&
      other.title == title &&
      other.desktop == desktop &&
      other.exited == exited &&
      other.closed == closed &&
      other.cols == cols &&
      other.rows == rows;

  @override
  int get hashCode => Object.hash(
    loaded,
    lost,
    offline,
    error,
    note,
    title,
    desktop,
    exited,
    closed,
    cols,
    rows,
  );
}

/// One open terminal: its `term/<id>` subscription, the grid, typing and
/// resizing.
///
/// Events are applied to [screen] as they arrive (outside any build); the
/// painter repaints from it at the next frame, and only [TermStatus]
/// changes rebuild widgets. Big events (a resize snapshot, a burst of
/// scrolled lines) are decoded on a helper isolate, in order.
class TermController extends Notifier<TermStatus> {
  TermController(this.key);

  final TermKey key;

  static const resubscribeAfter = Duration(seconds: 2);

  /// Events at least this long (JSON text) are decoded off the UI isolate.
  static const offloadOver = 64 * 1024;

  /// The most one `term.input` carries (the protocol allows 1 MiB).
  static const maxInput = 512 * 1024;

  final screen = TermScreen();

  /// Bumped when the view should go back to the bottom (typing).
  final toBottom = ValueNotifier<int>(0);

  LinkHandle? _link;
  StreamSubscription<LinkEvent>? _sub;
  Timer? _retry;
  bool _stopped = false;
  int _gen = 0;
  Future<void> _chain = Future.value();
  int _decoding = 0;
  final _pending = <int>[];
  bool _resumed = false;
  bool _sending = false;
  (int, int)? _asked;

  /// Scroll offsets, kept across layout rebuilds.
  double scrollY = double.infinity;
  double scrollX = 0;

  @override
  TermStatus build() {
    ref.onDispose(() {
      _gen++;
      _retry?.cancel();
      unawaited(_sub?.cancel());
      _sub = null;
      screen.dispose();
      toBottom.dispose();
    });
    ref.listen(
      connectionsProvider.select((c) => c.of(key.machineId)),
      (_, m) => _sync(m),
    );
    final m = ref.read(connectionsProvider).of(key.machineId);
    scheduleMicrotask(() {
      if (ref.mounted) _sync(m);
    });
    return const TermStatus();
  }

  void _sync(MachineConnection? m) {
    final offline = !_online(m);
    if (offline != state.offline) state = state.copyWith(offline: offline);
    if (offline) _pending.clear();
    final l = m?.link;
    if (identical(l, _link)) return;
    _retry?.cancel();
    unawaited(_sub?.cancel());
    _sub = null;
    // A new link: what was typed for the old one isn't sent minutes
    // later, and the next snapshot comes after a gap.
    _pending.clear();
    if (screen.loaded) _resumed = true;
    _link = l;
    if (l != null && !_stopped) _listen(l);
  }

  void _listen(LinkHandle link) {
    var delivered = false;
    final Stream<LinkEvent> stream;
    try {
      stream = link.subscribe(key.topic);
    } on LinkError catch (e) {
      debugPrint('sai term: subscribe ${key.topic}: $e');
      return;
    }
    late final StreamSubscription<LinkEvent> sub;
    sub = stream.listen((e) {
      if (!ref.mounted || !identical(_sub, sub)) return;
      switch (e) {
        case LinkEvent_Lost():
          _lost(link, delivered);
        case LinkEvent_Snapshot(:final field0):
          delivered = true;
          _incoming(field0, snapshot: true);
        case LinkEvent_Event(:final field0):
          delivered = true;
          _incoming(field0, snapshot: false);
      }
    }, onError: (Object e) => debugPrint('sai term: ${key.topic}: $e'));
    _sub = sub;
  }

  void _lost(LinkHandle link, bool delivered) {
    _sub = null;
    _pending.clear();
    if (state.closed) return;
    if (screen.loaded) _resumed = true;
    if (!delivered && link.isConnected && !link.isRefused) {
      state = state.copyWith(
        error: () => "This terminal isn't on the computer any more.",
      );
      return;
    }
    state = state.copyWith(lost: true);
    if (!link.isConnected || link.isRefused) return;
    _retry?.cancel();
    _retry = Timer(resubscribeAfter, () {
      if (ref.mounted && identical(_link, link) && _sub == null) _listen(link);
    });
  }

  static Future<TermFrame?> _offload(String text, bool snapshot) =>
      Isolate.run(() => decodeFrame((text, snapshot)));

  /// Decode and apply one event, keeping the order: a big one is decoded
  /// on a helper isolate and anything after it waits for it.
  void _incoming(String text, {required bool snapshot}) {
    final gen = _gen;
    if (text.length < offloadOver && _decoding == 0) {
      _apply(decodeFrame((text, snapshot)));
      return;
    }
    _decoding++;
    final frame = text.length < offloadOver
        ? Future.value(decodeFrame((text, snapshot)))
        : _offload(text, snapshot);
    _chain = _chain.then((_) async {
      TermFrame? f;
      try {
        f = await frame;
      } catch (e) {
        debugPrint('sai term: decode: $e');
      }
      _decoding--;
      if (ref.mounted && gen == _gen) _apply(f);
    });
  }

  void _apply(TermFrame? f) {
    if (f == null) return;
    switch (f) {
      case TermFailed(:final error):
        _stop();
        state = state.copyWith(
          error: () => error == 'unknown terminal'
              ? "This terminal isn't on the computer any more."
              : error,
        );
        return;
      case TermClosed():
        _stop();
        state = state.copyWith(closed: true, lost: false);
        return;
      case TermSnapshot():
        // The resize asked for (if any) has landed.
        _asked = null;
        screen.apply(f, resumed: _resumed);
        _resumed = false;
      case TermUpdate():
        screen.apply(f);
    }
    final s = screen;
    final next = state.copyWith(
      loaded: true,
      lost: false,
      error: () => null,
      // A fresh screen (back from a reconnect): passing notes are stale.
      note: f is TermSnapshot ? () => null : null,
      title: s.title,
      desktop: s.desktop,
      exited: s.exited,
      cols: s.cols,
      rows: s.rows,
    );
    if (next != state) state = next;
  }

  void _stop() {
    _stopped = true;
    _retry?.cancel();
    unawaited(_sub?.cancel());
    _sub = null;
  }

  /// Type [text] (UTF-8 bytes, `\r` for enter, escape sequences for keys)
  /// into the terminal, in order. The view goes back to the bottom.
  void send(String text) {
    if (text.isEmpty || state.closed || state.error != null) return;
    final link = _link;
    if (state.offline || state.lost || link == null || !link.isConnected) {
      // Typing into a terminal that can't hear it: refused, not queued
      // (it would land minutes later, wherever the shell is by then).
      state = state.copyWith(note: () => 'Not connected: that wasn\'t sent.');
      return;
    }
    _pending.addAll(utf8.encode(text));
    toBottom.value++;
    unawaited(_pump());
  }

  /// One request at a time, so bytes arrive in the order typed; what is
  /// typed meanwhile goes out together.
  Future<void> _pump() async {
    if (_sending) return;
    _sending = true;
    try {
      while (_pending.isNotEmpty) {
        final link = _link;
        if (link == null || !link.isConnected) break;
        final n = _pending.length < maxInput ? _pending.length : maxInput;
        final chunk = _pending.sublist(0, n);
        _pending.removeRange(0, n);
        try {
          await link.call('term.input', {
            'id': key.id,
            'data': base64Encode(chunk),
          });
          if (ref.mounted && state.note != null) {
            state = state.copyWith(note: () => null);
          }
        } catch (e) {
          if (!ref.mounted) return;
          state = state.copyWith(
            note: () => "Not sent to the terminal: ${errorText(e)}",
          );
        }
        if (!ref.mounted) return;
      }
    } finally {
      _sending = false;
    }
  }

  /// Resize a device's terminal to fit the view. A desktop terminal keeps
  /// the desktop's size.
  Future<void> fit(int cols, int rows) async {
    final s = state;
    if (!s.loaded || s.desktop || s.closed || s.error != null) return;
    final want = (cols.clamp(2, 400), rows.clamp(2, 200));
    if (want == (s.cols, s.rows) || want == _asked) return;
    final link = _link;
    if (link == null || !link.isConnected) return;
    _asked = want;
    try {
      await link.call('term.resize', {
        'id': key.id,
        'cols': want.$1,
        'rows': want.$2,
      });
    } catch (e) {
      // Asked again on the next layout.
      if (_asked == want) _asked = null;
      if (ref.mounted) {
        state = state.copyWith(note: () => "Didn't resize: ${errorText(e)}");
      }
    }
  }
}

final termProvider = NotifierProvider.autoDispose
    .family<TermController, TermStatus, TermKey>(TermController.new);
