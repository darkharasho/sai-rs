import 'package:flutter/widgets.dart';

import '../kit/kit.dart';
import '../theme/sai_theme.dart';
import '../theme/tokens.g.dart';
import 'screen.dart';
import 'shell_state.dart';
import 'views.dart';

/// The app's controls in a side column ([SideColumn]), where the system
/// puts its own toolbar and tab bar (the iPhone Duo cover screen), top to
/// bottom: nothing beside the status bar, the menu and the running turn's
/// clock, then the views at the foot.
class SideRail extends StatelessWidget {
  const SideRail({
    super.key,
    required this.column,
    required this.active,
    required this.onView,
    required this.onMenu,
    this.clock,
  });

  final SideColumn column;
  final SaiView? active;
  final ValueChanged<SaiView> onView;
  final VoidCallback onMenu;

  /// The spinner and elapsed time while a turn runs.
  final Widget? clock;

  /// Labels for the tabs, longest first: the first set that fits the
  /// column is used.
  static const labelSets = [
    ['chat', 'files', 'canvas'],
    ['chat', 'file', 'cnvs'],
    ['c', 'f', 'v'],
  ];

  /// The labels that fit [width] in [style].
  static List<String> labelsFor(
    double width,
    TextStyle style,
    TextScaler scaler,
  ) {
    for (final set in labelSets) {
      var fits = true;
      for (final l in set) {
        final p = TextPainter(
          text: TextSpan(text: l.toUpperCase(), style: style),
          maxLines: 1,
          textDirection: TextDirection.ltr,
          textScaler: scaler,
        )..layout();
        final w = p.width;
        p.dispose();
        if (w > width) {
          fits = false;
          break;
        }
      }
      if (fits) return set;
    }
    return labelSets.last;
  }

  @override
  Widget build(BuildContext context) {
    final t = SaiTheme.of(context);
    final c = t.colors;
    final w = column.width;
    // Room for a label inside a tab: the column less the tab's inset and
    // its own padding.
    final labels = labelsFor(
      w - 2 * SaiSpace.xs - 2 * SaiSpace.xxs,
      t.caption,
      MediaQuery.textScalerOf(context),
    );
    final edge = BorderSide(color: c.line);
    return SizedBox(
      key: ShellKeys.rail,
      width: w,
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          // The status bar's part: the system draws there.
          SizedBox(height: column.top),
          Expanded(
            child: DecoratedBox(
              decoration: BoxDecoration(
                color: c.surface,
                border: Border(
                  left: column.right ? edge : BorderSide.none,
                  right: column.right ? BorderSide.none : edge,
                  top: edge,
                ),
              ),
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: [
                  // Where the status bar ends isn't known: keep the menu
                  // and clock low, with the tabs, away from the camera.
                  if (column.anchorLow) const Spacer(),
                  SaiPressable(
                    key: ShellKeys.menu,
                    label: 'Open projects, chats and files',
                    onTap: onMenu,
                    builder: (context, pressed) => Center(
                      child: SizedBox(
                        width: 16,
                        height: 11,
                        child: Column(
                          mainAxisAlignment: MainAxisAlignment.spaceBetween,
                          children: [
                            for (var i = 0; i < 3; i++)
                              SizedBox(
                                height: 1.5,
                                width: 16,
                                child: ColoredBox(
                                  color: pressed ? c.fg : c.muted,
                                ),
                              ),
                          ],
                        ),
                      ),
                    ),
                  ),
                  ?clock,
                  if (!column.anchorLow) const Spacer(),
                  Column(
                    key: ShellKeys.railViews,
                    crossAxisAlignment: CrossAxisAlignment.stretch,
                    children: [
                      for (final (i, v) in SaiView.numbered.indexed)
                        _Tab(
                          key: ShellKeys.railTab(v),
                          label: labels[i],
                          title: v.title,
                          on: v == active,
                          onTap: () => onView(v),
                        ),
                    ],
                  ),
                  SizedBox(height: column.bottom + SaiSpace.xs),
                ],
              ),
            ),
          ),
        ],
      ),
    );
  }
}

/// A rail tab: a touch-target-tall cell, the active one inverted.
class _Tab extends StatelessWidget {
  const _Tab({
    super.key,
    required this.label,
    required this.title,
    required this.on,
    required this.onTap,
  });

  final String label;
  final String title;
  final bool on;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final t = SaiTheme.of(context);
    final c = t.colors;
    return SaiPressable(
      onTap: onTap,
      selected: on,
      label: title,
      builder: (context, pressed) => Padding(
        padding: const EdgeInsets.symmetric(horizontal: SaiSpace.xs),
        child: SizedBox(
          width: double.infinity,
          child: DecoratedBox(
            decoration: BoxDecoration(
              color: on ? c.fg : (pressed ? c.highlight : null),
              border: Border.all(color: on ? c.fg : c.line),
              borderRadius: BorderRadius.circular(SaiSpace.radius),
            ),
            child: SizedBox(
              // The touch target less a little air above and below.
              height: SaiKit.minTouch - 2 * SaiSpace.xs,
              child: Center(
                child: Padding(
                  padding: const EdgeInsets.symmetric(horizontal: SaiSpace.xxs),
                  child: SaiLabel(label, color: on ? c.bg : c.muted),
                ),
              ),
            ),
          ),
        ),
      ),
    );
  }
}
