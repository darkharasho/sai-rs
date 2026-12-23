import 'package:flutter/widgets.dart';

import '../theme/sai_theme.dart';
import '../theme/tokens.g.dart';
import 'label.dart';
import 'pressable.dart';
import 'sizes.dart';

/// The menu over selected (read-only) text: COPY, SELECT ALL… in a
/// hairline box by the selection. For [SelectableRegion]'s
/// `contextMenuBuilder`; text fields use the system menu.
class SaiSelectionMenu extends StatelessWidget {
  const SaiSelectionMenu({
    super.key,
    required this.anchors,
    required this.items,
  });

  /// From a [SelectableRegionState].
  factory SaiSelectionMenu.of(SelectableRegionState state) => SaiSelectionMenu(
    anchors: state.contextMenuAnchors,
    items: state.contextMenuButtonItems,
  );

  final TextSelectionToolbarAnchors anchors;
  final List<ContextMenuButtonItem> items;

  static String _label(ContextMenuButtonItem i) =>
      i.label ??
      switch (i.type) {
        ContextMenuButtonType.copy => 'Copy',
        ContextMenuButtonType.selectAll => 'Select all',
        ContextMenuButtonType.cut => 'Cut',
        ContextMenuButtonType.paste => 'Paste',
        ContextMenuButtonType.delete => 'Delete',
        ContextMenuButtonType.lookUp => 'Look up',
        ContextMenuButtonType.searchWeb => 'Search',
        ContextMenuButtonType.share => 'Share',
        _ => '',
      };

  @override
  Widget build(BuildContext context) {
    final t = SaiTheme.of(context);
    final c = t.colors;
    final shown = [
      for (final i in items)
        if (_label(i).isNotEmpty) i,
    ];
    if (shown.isEmpty) return const SizedBox.shrink();
    final pad = MediaQuery.paddingOf(context).top + SaiSpace.s;
    return Padding(
      padding: EdgeInsets.fromLTRB(SaiSpace.s, pad, SaiSpace.s, 0),
      child: CustomSingleChildLayout(
        delegate: TextSelectionToolbarLayoutDelegate(
          anchorAbove: anchors.primaryAnchor - Offset(SaiSpace.s, pad),
          anchorBelow:
              (anchors.secondaryAnchor ?? anchors.primaryAnchor) -
              Offset(SaiSpace.s, pad),
        ),
        child: DecoratedBox(
          decoration: BoxDecoration(
            color: c.raised,
            border: Border.all(color: c.lineStrong),
            borderRadius: BorderRadius.circular(SaiSpace.radius),
          ),
          // One touch-target tall: the layout's constraints are loose, and
          // the pressables would otherwise grow to the screen's height.
          child: SizedBox(
            height: SaiKit.minTouch,
            child: Row(
              mainAxisSize: MainAxisSize.min,
              children: [
                for (final i in shown)
                  SaiPressable(
                    onTap: i.onPressed,
                    builder: (context, pressed) => ColoredBox(
                      color: pressed ? c.highlight : const Color(0x00000000),
                      child: Padding(
                        padding: const EdgeInsets.symmetric(
                          horizontal: SaiSpace.m,
                        ),
                        child: SaiLabel(_label(i), color: c.fg),
                      ),
                    ),
                  ),
              ],
            ),
          ),
        ),
      ),
    );
  }
}
