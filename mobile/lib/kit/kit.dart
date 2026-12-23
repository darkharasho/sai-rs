/// sai-rs's own widget set for the phone app: hairlines, 2 px corners,
/// uppercase mono labels, an inverted active state. No Material or
/// Cupertino visuals; everything reads [SaiTheme].
library;

export 'button.dart';
export 'chip.dart';
export 'hairline.dart';
export 'keycap.dart';
export 'label.dart';
export 'pressable.dart';
export 'row.dart';
export 'selection_menu.dart';
export 'sheet.dart';
export 'text_field.dart';

/// Kit-wide sizes that aren't theme tokens.
abstract final class SaiKit {
  /// The smallest box a finger can hit reliably (Apple's 44 pt). Dense
  /// controls draw smaller and pad their hit area up to this.
  static const minTouch = 44.0;
}
