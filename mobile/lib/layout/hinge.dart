import 'dart:ui' show DisplayFeature, DisplayFeatureType;

import 'package:flutter/widgets.dart';

import '../kit/kit.dart';
import '../theme/sai_theme.dart';

/// A fold or hinge that splits the window in two, read from
/// [MediaQuery.displayFeatures] (window coordinates, logical pixels).
@immutable
class Hinge {
  const Hinge(this.bounds, this.axis);

  /// What the hinge covers. Zero wide for a flat fold.
  final Rect bounds;

  /// [Axis.vertical]: a line down the window (panes left and right).
  /// [Axis.horizontal]: across it (panes above and below).
  final Axis axis;

  /// The first fold or hinge in [features] that runs edge to edge across a
  /// window of [size]. Cutouts don't split the window.
  static Hinge? find(List<DisplayFeature> features, Size size) {
    for (final f in features) {
      if (f.type != DisplayFeatureType.hinge &&
          f.type != DisplayFeatureType.fold) {
        continue;
      }
      final b = f.bounds;
      if (b.top <= 0 && b.bottom >= size.height && b.left > 0) {
        if (b.right < size.width) return Hinge(b, Axis.vertical);
      }
      if (b.left <= 0 && b.right >= size.width && b.top > 0) {
        if (b.bottom < size.height) return Hinge(b, Axis.horizontal);
      }
    }
    return null;
  }

  /// The window's hinge, if any. The shell sits at the window's origin, so
  /// these coordinates are its own.
  static Hinge? of(BuildContext context) =>
      find(MediaQuery.displayFeaturesOf(context), MediaQuery.sizeOf(context));
}

/// Two panes side by side, split by a hairline; or, when [hinge] is given,
/// split at it with nothing drawn on it. A horizontal hinge stacks them.
///
/// Each pane gets the window's safe-area padding for its own edges only.
class SplitPanes extends StatelessWidget {
  const SplitPanes({
    super.key,
    required this.start,
    required this.end,
    required this.startExtent,
    this.hinge,
  });

  final Widget start;
  final Widget end;

  /// The start pane's width when there is no hinge.
  final double startExtent;
  final Hinge? hinge;

  @override
  Widget build(BuildContext context) {
    final c = SaiTheme.of(context).colors;
    final h = hinge;
    if (h != null && h.axis == Axis.horizontal) {
      return Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          SizedBox(
            height: h.bounds.top,
            child: _edges(context, start, bottom: false),
          ),
          SizedBox(
            height: h.bounds.height,
            child: ColoredBox(color: c.bg),
          ),
          Expanded(child: _edges(context, end, top: false)),
        ],
      );
    }
    final width = h?.bounds.left ?? startExtent;
    return Row(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        SizedBox(width: width, child: _edges(context, start, right: false)),
        if (h != null)
          SizedBox(
            width: h.bounds.width,
            child: ColoredBox(color: c.bg),
          )
        else
          const Hairline(vertical: true),
        Expanded(child: _edges(context, end, left: false)),
      ],
    );
  }

  /// Drop the padding of the edges a pane doesn't touch.
  static Widget _edges(
    BuildContext context,
    Widget child, {
    bool left = true,
    bool top = true,
    bool right = true,
    bool bottom = true,
  }) => MediaQuery.removePadding(
    context: context,
    removeLeft: !left,
    removeTop: !top,
    removeRight: !right,
    removeBottom: !bottom,
    child: child,
  );
}
