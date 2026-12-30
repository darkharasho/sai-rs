import 'package:flutter/foundation.dart';
import 'package:flutter/widgets.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';

import '../theme/sai_theme.dart';

/// The app's icons: Lucide (ISC licence; the font comes with the MIT
/// `lucide_icons_flutter` package), thin strokes like Zed's. Every place
/// names its icon here, so a change of set is one file.
abstract final class SaiIcons {
  static const menu = LucideIcons.menu;
  static const back = LucideIcons.chevronLeft;
  static const chevronRight = LucideIcons.chevronRight;
  static const chevronDown = LucideIcons.chevronDown;
  static const send = LucideIcons.arrowUp;
  static const stop = LucideIcons.square;
  static const close = LucideIcons.x;
  static const plus = LucideIcons.plus;
  static const answer = LucideIcons.cornerDownRight;
  static const retry = LucideIcons.rotateCw;
  static const swap = LucideIcons.arrowLeftRight;

  // Task boxes and options.
  static const box = LucideIcons.square;
  static const boxChecked = LucideIcons.squareCheck;
  static const boxFlagged = LucideIcons.squareDot;
  static const radio = LucideIcons.circle;
  static const radioOn = LucideIcons.circleDot;

  // Tools and thinking.
  static const terminal = LucideIcons.terminal;
  static const fileText = LucideIcons.fileText;
  static const pencil = LucideIcons.pencil;
  static const search = LucideIcons.search;
  static const globe = LucideIcons.globe;
  static const wrench = LucideIcons.wrench;
  static const agent = LucideIcons.bot;
  static const brain = LucideIcons.brain;

  // Files.
  static const folder = LucideIcons.folder;
  static const folderOpen = LucideIcons.folderOpen;
  static const file = LucideIcons.file;
  static const link = LucideIcons.link;

  // Editing.
  static const save = LucideIcons.save;
  static const undo = LucideIcons.undo2;
  static const redo = LucideIcons.redo2;
  static const tab = LucideIcons.arrowRightToLine;
  static const left = LucideIcons.arrowLeft;
  static const right = LucideIcons.arrowRight;
  static const up = LucideIcons.arrowUp;
  static const down = LucideIcons.arrowDown;

  // Attachments.
  static const paperclip = LucideIcons.paperclip;
  static const image = LucideIcons.image;
  static const camera = LucideIcons.camera;
  static const clipboard = LucideIcons.clipboard;

  // Terminal.
  static const arrowLeft = LucideIcons.arrowLeft;
  static const arrowRight = LucideIcons.arrowRight;
  static const arrowUp = LucideIcons.arrowUp;
  static const arrowDown = LucideIcons.arrowDown;
  static const keyboard = LucideIcons.keyboard;
  static const keyboardOff = LucideIcons.keyboardOff;

  // Git and search.
  static const branch = LucideIcons.gitBranch;
  static const pull = LucideIcons.arrowDownToLine;
  static const push = LucideIcons.arrowUpFromLine;
  static const stage = LucideIcons.plus;
  static const unstage = LucideIcons.minus;
  static const check = LucideIcons.check;
  static const matchCase = LucideIcons.caseSensitive;
  static const regex = LucideIcons.regex;
  static const wholeWord = LucideIcons.wholeWord;
}

/// The icon for a tool call, by the tool's name (Claude's and Codex's).
IconData toolIcon(String name) => switch (name) {
  'Bash' ||
  'bash' ||
  'shell' ||
  'exec_command' ||
  'run_command' => SaiIcons.terminal,
  'Read' || 'read_file' || 'view' => SaiIcons.fileText,
  'Edit' ||
  'MultiEdit' ||
  'Write' ||
  'NotebookEdit' ||
  'edit_file' ||
  'write_file' ||
  'apply_patch' => SaiIcons.pencil,
  'Grep' || 'Glob' || 'search' || 'grep' || 'find' || 'LS' => SaiIcons.search,
  'WebFetch' || 'WebSearch' || 'web_search' || 'fetch' => SaiIcons.globe,
  'Task' || 'Agent' => SaiIcons.agent,
  _ => SaiIcons.wrench,
};

/// A Lucide icon, muted unless told otherwise. [small] (16) for rows and
/// inline marks, [large] (18) for buttons.
class SaiIcon extends StatelessWidget {
  const SaiIcon(
    this.icon, {
    super.key,
    this.size = small,
    this.color,
    this.label,
  });

  static const double small = 16;
  static const double large = 18;

  final IconData icon;
  final double size;
  final Color? color;

  /// For screen readers; none when the icon sits beside its own text.
  final String? label;

  @override
  Widget build(BuildContext context) => Icon(
    icon,
    size: size,
    color: color ?? SaiTheme.of(context).colors.muted,
    semanticLabel: label,
  );
}

/// Lucide's licence (the icons in the font). The package's own MIT
/// licence comes with it automatically; this one doesn't.
const lucideLicense = '''ISC License

Copyright (c) for portions of Lucide are held by Cole Bemis 2013-2022 as part of Feather (MIT). All other copyright (c) for Lucide are held by Lucide Contributors 2022.

Permission to use, copy, modify, and/or distribute this software for any purpose with or without fee is hereby granted, provided that the above copyright notice and this permission notice appear in all copies.

THE SOFTWARE IS PROVIDED "AS IS" AND THE AUTHOR DISCLAIMS ALL WARRANTIES WITH REGARD TO THIS SOFTWARE INCLUDING ALL IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS. IN NO EVENT SHALL THE AUTHOR BE LIABLE FOR ANY SPECIAL, DIRECT, INDIRECT, OR CONSEQUENTIAL DAMAGES OR ANY DAMAGES WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS, WHETHER IN AN ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION, ARISING OUT OF OR IN CONNECTION WITH THE USE OR PERFORMANCE OF THIS SOFTWARE.''';

/// Adds [lucideLicense] to the app's licences (once, at start).
void registerLucideLicense() => LicenseRegistry.addLicense(
  () =>
      Stream.value(const LicenseEntryWithLineBreaks(['lucide'], lucideLicense)),
);
