import 'package:flutter/widgets.dart';

import '../theme/sai_theme.dart';
import '../theme/tokens.g.dart';
import 'hairline.dart';
import 'label.dart';

/// A panel that comes up from the bottom edge: surface fill, a hairline
/// on top, an uppercase header and the content. Show one with
/// [showSaiSheet].
class SaiSheet extends StatelessWidget {
  const SaiSheet({
    super.key,
    required this.title,
    required this.child,
    this.trailing,
    this.padded = true,
  });

  final String title;
  final Widget child;

  /// Right of the header, e.g. a close button.
  final Widget? trailing;

  /// Space around [child]; false for a list of rows that runs edge to
  /// edge, like the panes' lists.
  final bool padded;

  @override
  Widget build(BuildContext context) {
    final t = SaiTheme.of(context);
    final pad = MediaQuery.maybePaddingOf(context) ?? EdgeInsets.zero;
    final bottom = pad.bottom;
    return DecoratedBox(
      decoration: BoxDecoration(
        color: t.colors.surface,
        border: Border(top: BorderSide(color: t.colors.line)),
      ),
      // Clear of side insets (the Duo cover's controls down the right).
      child: Padding(
        padding: EdgeInsets.only(left: pad.left, right: pad.right),
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            SizedBox(
              height: t.type.row + SaiSpace.s,
              child: Padding(
                padding: const EdgeInsets.symmetric(horizontal: SaiSpace.m),
                child: Row(
                  children: [
                    Expanded(child: SaiLabel(title)),
                    ?trailing,
                  ],
                ),
              ),
            ),
            const Hairline(),
            Padding(
              padding: padded
                  ? EdgeInsets.fromLTRB(
                      SaiSpace.m,
                      SaiSpace.m,
                      SaiSpace.m,
                      SaiSpace.m + bottom,
                    )
                  : EdgeInsets.only(bottom: bottom),
              child: child,
            ),
          ],
        ),
      ),
    );
  }
}

/// Pushes [builder]'s sheet over a scrim; tapping the scrim or going back
/// closes it.
Future<T?> showSaiSheet<T>(BuildContext context, WidgetBuilder builder) {
  final scrim = SaiTheme.of(context).colors.scrim;
  return Navigator.of(context).push<T>(_SheetRoute<T>(builder, scrim));
}

class _SheetRoute<T> extends PopupRoute<T> {
  _SheetRoute(this.builder, this.scrim);

  final WidgetBuilder builder;
  final Color scrim;

  @override
  Color? get barrierColor => scrim;

  @override
  bool get barrierDismissible => true;

  @override
  String? get barrierLabel => 'Close';

  @override
  Duration get transitionDuration => const Duration(milliseconds: 160);

  @override
  Widget buildPage(
    BuildContext context,
    Animation<double> animation,
    Animation<double> secondaryAnimation,
  ) {
    return Align(
      alignment: Alignment.bottomCenter,
      child: MediaQuery.removeViewInsets(
        context: context,
        removeBottom: true,
        child: Padding(
          // Ride above the keyboard.
          padding: EdgeInsets.only(
            bottom: MediaQuery.viewInsetsOf(context).bottom,
          ),
          child: Builder(builder: builder),
        ),
      ),
    );
  }

  @override
  Widget buildTransitions(
    BuildContext context,
    Animation<double> animation,
    Animation<double> secondaryAnimation,
    Widget child,
  ) {
    return SlideTransition(
      position: Tween(
        begin: const Offset(0, 1),
        end: Offset.zero,
      ).animate(CurvedAnimation(parent: animation, curve: Curves.easeOutCubic)),
      child: child,
    );
  }
}
