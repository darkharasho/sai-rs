import 'dart:ui' show Size;

/// The three layouts, chosen by window width (not by device).
enum SaiLayout {
  /// Under 600 dp: a phone, or a foldable folded. One pane at a time.
  compact,

  /// 600 to 1023 dp: a foldable unfolded, an iPad in portrait or split.
  /// A list pane and a content pane.
  medium,

  /// 1024 dp and up: an iPad in landscape or Stage Manager. Sidebar,
  /// tabbed centre and a chat pane.
  expanded,
}

abstract final class SaiBreakpoints {
  static const medium = 600.0;
  static const expanded = 1024.0;
}

SaiLayout layoutFor(double width) => width < SaiBreakpoints.medium
    ? SaiLayout.compact
    : width < SaiBreakpoints.expanded
    ? SaiLayout.medium
    : SaiLayout.expanded;

/// Windows shorter than this, in the compact layout, use the short
/// variant: views in the header, no bottom strip, a one-row composer
/// (an iPhone Duo's cover screen, a phone in a split or zoomed).
const shortHeight = 720.0;

/// The compact layout on a short window ([shortHeight]).
bool isShortLayout(Size window) =>
    layoutFor(window.width) == SaiLayout.compact && window.height < shortHeight;
