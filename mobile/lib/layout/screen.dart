/// What the screen around the app looks like: iOS's status bar frame
/// (from the `sai/screen` channel, ios/Runner/AppDelegate.swift) and a
/// side control column, like the iPhone Duo cover screen's, where the
/// camera, the status bar and the system's toolbar and tab bar run down
/// the trailing edge instead of across the top and bottom.
library;

import 'dart:async';

import 'dart:ui' show ViewPadding;

import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

/// What iOS says about the screen, in points (window coordinates). Null
/// fields: not known (other platforms, tests, older builds).
@immutable
class NativeScreen {
  const NativeScreen({this.statusBar, this.safeArea});

  /// `UIStatusBarManager.statusBarFrame`.
  final Rect? statusBar;

  /// The key window's `safeAreaInsets`.
  final EdgeInsets? safeArea;

  static NativeScreen from(Object? j) {
    final m = j is Map ? j : const {};
    List<double>? four(Object? v) {
      if (v is! List || v.length != 4) return null;
      final out = [
        for (final x in v)
          if (x is num) x.toDouble(),
      ];
      return out.length == 4 ? out : null;
    }

    final f = four(m['statusBarFrame']);
    final s = four(m['safeAreaInsets']);
    return NativeScreen(
      statusBar: f == null ? null : Rect.fromLTWH(f[0], f[1], f[2], f[3]),
      // top, left, bottom, right
      safeArea: s == null ? null : EdgeInsets.fromLTRB(s[1], s[0], s[3], s[2]),
    );
  }

  @override
  bool operator ==(Object other) =>
      other is NativeScreen &&
      other.statusBar == statusBar &&
      other.safeArea == safeArea;

  @override
  int get hashCode => Object.hash(statusBar, safeArea);
}

/// The platform asks iOS for the screen ([NativeScreenNotifier]).
bool get nativeScreenAvailable =>
    !kIsWeb && defaultTargetPlatform == TargetPlatform.iOS;

/// Asks iOS for the screen at start, after the first frame, when the app
/// comes back to the front, and when the window's size or safe area
/// changes (rotation, a resize; not the keyboard). Elsewhere it stays
/// empty.
class NativeScreenNotifier extends Notifier<NativeScreen>
    with WidgetsBindingObserver {
  static const channel = MethodChannel('sai/screen');

  /// The window's size and view padding at the last fetch: a metrics
  /// change that leaves both alone (the keyboard moving) needs none.
  (Size, ViewPadding)? _seen;

  @override
  NativeScreen build() {
    if (!nativeScreenAvailable) return const NativeScreen();
    final binding = WidgetsBinding.instance;
    binding.addObserver(this);
    ref.onDispose(() => binding.removeObserver(this));
    scheduleMicrotask(_fetch);
    // The window may only have its final geometry once a frame is up.
    binding.addPostFrameCallback((_) {
      if (ref.mounted) unawaited(_fetch());
    });
    return const NativeScreen();
  }

  (Size, ViewPadding)? _metrics() {
    final views = WidgetsBinding.instance.platformDispatcher.views;
    if (views.isEmpty) return null;
    final v = views.first;
    return (v.physicalSize, v.viewPadding);
  }

  Future<void> _fetch() async {
    _seen = _metrics();
    try {
      final r = await channel.invokeMethod<Object?>('get');
      if (ref.mounted) state = NativeScreen.from(r);
    } on MissingPluginException {
      // An older build without the channel.
    } on PlatformException catch (e) {
      debugPrint('sai screen: $e');
    }
  }

  @override
  void didChangeMetrics() {
    final now = _metrics();
    if (now != null &&
        _seen != null &&
        now.$1 == _seen!.$1 &&
        _same(now.$2, _seen!.$2)) {
      return;
    }
    unawaited(_fetch());
  }

  static bool _same(ViewPadding a, ViewPadding b) =>
      a.left == b.left &&
      a.top == b.top &&
      a.right == b.right &&
      a.bottom == b.bottom;

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    if (state == AppLifecycleState.resumed) unawaited(_fetch());
  }
}

final nativeScreenProvider =
    NotifierProvider<NativeScreenNotifier, NativeScreen>(
      NativeScreenNotifier.new,
    );

/// A side inset column the system keeps for itself (camera, status bar,
/// its toolbars), where the app draws its rail.
@immutable
class SideColumn {
  const SideColumn({
    required this.right,
    required this.width,
    required this.top,
    required this.bottom,
    this.anchorLow = false,
  });

  /// On the right edge (else the left).
  final bool right;

  /// The column's width: the side inset.
  final double width;

  /// Where the status bar's part of the column ends: the rail starts
  /// below it.
  final double top;

  /// The inset below the rail (the home indicator).
  final double bottom;

  /// Where the status bar ends isn't known yet (iOS hasn't said): the
  /// rail's menu and clock sit low, just above its tabs, rather than at
  /// [top], which may be beside the camera.
  final bool anchorLow;

  /// A column is a side inset clearly wider than the other side's (a
  /// phone in landscape has two alike and gets none). Its top is the
  /// status bar's bottom when the status bar sits in it, else the top
  /// inset.
  static SideColumn? of(
    Size size,
    EdgeInsets viewPadding,
    NativeScreen screen, {
    bool native = false,
  }) {
    final l = viewPadding.left;
    final r = viewPadding.right;
    const least = 24.0;
    const margin = 16.0;
    final bool right;
    if (r >= least && r - l >= margin) {
      right = true;
    } else if (l >= least && l - r >= margin) {
      right = false;
    } else {
      return null;
    }
    final width = right ? r : l;
    final w = size.width;
    var top = viewPadding.top;
    final bar = screen.statusBar;
    if (bar != null && !bar.isEmpty) {
      final inColumn = right ? bar.right > w - width : bar.left < width;
      if (inColumn && bar.bottom > top) top = bar.bottom;
    }
    return SideColumn(
      right: right,
      width: width,
      top: top,
      bottom: viewPadding.bottom,
      // No frame, or an empty one (0×0): not known.
      anchorLow: native && (bar == null || bar.isEmpty),
    );
  }
}
