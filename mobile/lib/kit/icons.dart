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

  // Attachments.
  static const paperclip = LucideIcons.paperclip;
  static const image = LucideIcons.image;
  static const camera = LucideIcons.camera;
  static const clipboard = LucideIcons.clipboard;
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
