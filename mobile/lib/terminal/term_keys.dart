/// What keys send to a terminal: the bytes a desktop terminal would send
/// for them (xterm's encoding).
library;

import 'package:flutter/services.dart';

/// The key row's keys, left to right.
const termKeyNames = [
  'esc',
  'ctrl',
  'alt',
  'tab',
  'left',
  'up',
  'down',
  'right',
  '|',
  '~',
  '/',
  '-',
];

const _esc = '\x1b';

/// The CSI final letter of an arrow.
const _arrows = {'up': 'A', 'down': 'B', 'right': 'C', 'left': 'D'};

/// [text] typed with the sticky modifiers: ctrl turns a letter (and
/// `@[\]^_ ?`) into its control code; alt puts ESC before it.
String withMods(String text, {bool ctrl = false, bool alt = false}) {
  var s = text;
  if (ctrl && s.length == 1) s = _ctrlOf(s) ?? s;
  return alt ? '$_esc$s' : s;
}

String? _ctrlOf(String ch) {
  final c = ch.codeUnitAt(0);
  // a-z and A-Z: ^A..^Z.
  if ((c >= 0x61 && c <= 0x7a) || (c >= 0x41 && c <= 0x5a)) {
    return String.fromCharCode(c & 0x1f);
  }
  return switch (ch) {
    '@' || ' ' || '2' => '\x00',
    '[' || '3' => '\x1b',
    r'\' || '4' => '\x1c',
    ']' || '5' => '\x1d',
    '^' || '6' => '\x1e',
    '_' || '-' || '7' => '\x1f',
    '?' || '8' => '\x7f',
    _ => null,
  };
}

/// The bytes for key-row key [name] (not `ctrl` or `alt`, which are
/// sticky modifiers).
String keyRowBytes(String name, {bool ctrl = false, bool alt = false}) {
  if (_arrows[name] case final f?) return _arrow(f, ctrl: ctrl, alt: alt);
  return switch (name) {
    'esc' => alt ? '$_esc$_esc' : _esc,
    'tab' => ctrl ? '\t' : withMods('\t', alt: alt),
    _ => withMods(name, ctrl: ctrl, alt: alt),
  };
}

String _arrow(String f, {bool ctrl = false, bool alt = false}) {
  // xterm: 1 + shift 1, alt 2, ctrl 4.
  final mod = 1 + (alt ? 2 : 0) + (ctrl ? 4 : 0);
  return mod == 1 ? '$_esc[$f' : '$_esc[1;$mod$f';
}

/// The bytes for a hardware key that doesn't type text (arrows, escape,
/// enter, backspace, ctrl and alt combinations), or null to let it type.
String? hardwareKeyBytes(
  KeyEvent e, {
  required bool ctrl,
  required bool alt,
  required bool meta,
}) {
  if (e is KeyUpEvent) return null;
  if (meta) return null;
  final k = e.logicalKey;
  final arrow = {
    LogicalKeyboardKey.arrowUp: 'A',
    LogicalKeyboardKey.arrowDown: 'B',
    LogicalKeyboardKey.arrowRight: 'C',
    LogicalKeyboardKey.arrowLeft: 'D',
  }[k];
  if (arrow != null) return _arrow(arrow, ctrl: ctrl, alt: alt);
  final simple = {
    LogicalKeyboardKey.escape: _esc,
    LogicalKeyboardKey.enter: '\r',
    LogicalKeyboardKey.numpadEnter: '\r',
    LogicalKeyboardKey.backspace: '\x7f',
    LogicalKeyboardKey.tab: '\t',
    LogicalKeyboardKey.home: '$_esc[H',
    LogicalKeyboardKey.end: '$_esc[F',
    LogicalKeyboardKey.pageUp: '$_esc[5~',
    LogicalKeyboardKey.pageDown: '$_esc[6~',
    LogicalKeyboardKey.delete: '$_esc[3~',
  }[k];
  if (simple != null) return alt ? '$_esc$simple' : simple;
  if (ctrl || alt) {
    // The key's own label: with ctrl or option held, `character` is
    // already changed (a control code, or `ç` for option-c).
    final label = k.keyLabel;
    final ch = label.length == 1 ? label : (e.character ?? '');
    if (ch.length == 1) {
      return withMods(ch.toLowerCase(), ctrl: ctrl, alt: alt);
    }
  }
  return null;
}
