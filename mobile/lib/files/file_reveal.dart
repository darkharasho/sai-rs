import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../layout/shell_state.dart';
import 'files_data.dart';

/// A place in a file to bring into view once it is open (a search
/// result): the editor scrolls there and selects it, then clears it.
@immutable
class FileReveal {
  const FileReveal(this.file, this.line, {this.col = 0, this.length = 0});

  final FileKey file;

  /// 0-based line.
  final int line;

  /// 0-based column and length in Unicode scalars (the desktop's count);
  /// the editor turns them into UTF-16 against the line's text.
  final int col;
  final int length;

  @override
  bool operator ==(Object other) =>
      other is FileReveal &&
      other.file == file &&
      other.line == line &&
      other.col == col &&
      other.length == length;

  @override
  int get hashCode => Object.hash(file, line, col, length);
}

/// The place waiting to be revealed, if any.
class FileRevealNotifier extends Notifier<FileReveal?> {
  @override
  FileReveal? build() {
    // Leaving the file (another file, project or computer) drops it.
    ref.listen(shellProvider, (_, s) {
      final r = state;
      if (r == null) return;
      if (s.file != r.file.path ||
          s.project != r.file.root ||
          s.machineId != r.file.machineId) {
        state = null;
      }
    });
    return null;
  }

  void request(FileReveal r) => state = r;

  void clear() => state = null;
}

final fileRevealProvider = NotifierProvider<FileRevealNotifier, FileReveal?>(
  FileRevealNotifier.new,
);
