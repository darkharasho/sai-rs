import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../link/connections.dart';
import 'views.dart';

/// Where the user is: the computer and project, the chat, the view, and
/// the file or canvas open in it. The shell's only navigation state; every
/// layout reads the same one, so turning or unfolding the device keeps the
/// place.
@immutable
class ShellState {
  const ShellState({
    this.machineId,
    this.project,
    this.chatId,
    this.newChat = false,
    this.view = SaiView.chat,
    this.centre = SaiView.files,
    this.file,
    this.canvas,
    this.terminal,
    this.gitPath,
    this.gitStaged = false,
  });

  /// The paired computer (desktop id).
  final String? machineId;

  /// The project root on that computer. Null: the inbox (home).
  final String? project;

  /// The open chat, if any.
  final String? chatId;

  /// A new chat is being written (no id until it is sent; Task 7).
  final bool newChat;

  /// The view in front: the bottom strip's (compact), the list pane's
  /// (medium). Only [SaiView.available] views.
  final SaiView view;

  /// The expanded layout's centre tab (never [SaiView.chat]: chat has its
  /// own pane there).
  final SaiView centre;

  /// The file open in the files view: a path relative to [project].
  final String? file;

  /// The canvas open in the canvas view (its name).
  final String? canvas;

  /// The terminal open in the terminal view (its id), or [newTerminal]
  /// while one is being started.
  final String? terminal;

  /// [terminal] while a new terminal starts (it gets its id once the
  /// view knows its size).
  static const newTerminal = '';

  /// The file whose diff the git view shows (relative to [project]), and
  /// which side: the index ([gitStaged]) or the working tree.
  final String? gitPath;
  final bool gitStaged;

  ShellState copyWith({
    String? Function()? machineId,
    String? Function()? project,
    String? Function()? chatId,
    bool? newChat,
    SaiView? view,
    SaiView? centre,
    String? Function()? file,
    String? Function()? canvas,
    String? Function()? terminal,
    String? Function()? gitPath,
    bool? gitStaged,
  }) => ShellState(
    machineId: machineId != null ? machineId() : this.machineId,
    project: project != null ? project() : this.project,
    chatId: chatId != null ? chatId() : this.chatId,
    newChat: newChat ?? this.newChat,
    view: view ?? this.view,
    centre: centre ?? this.centre,
    file: file != null ? file() : this.file,
    canvas: canvas != null ? canvas() : this.canvas,
    terminal: terminal != null ? terminal() : this.terminal,
    gitPath: gitPath != null ? gitPath() : this.gitPath,
    gitStaged: gitStaged ?? this.gitStaged,
  );
}

/// The shell's navigation. Screens call these; nothing else moves the
/// place.
class Shell extends Notifier<ShellState> {
  @override
  ShellState build() {
    // A computer that was forgotten (here, or its pairing went away) takes
    // the place with it: back to the inbox.
    ref.listen(connectionsProvider, (_, next) {
      final id = state.machineId;
      if (id != null && next.loaded && next.of(id) == null) home();
    });
    return const ShellState();
  }

  /// Back to the inbox.
  void home() => state = ShellState(view: state.view, centre: state.centre);

  /// Open [project] on [machineId] (no chat, no file yet).
  void openProject(String machineId, String project) {
    if (state.machineId == machineId && state.project == project) return;
    state = ShellState(
      machineId: machineId,
      project: project,
      view: state.view,
      centre: state.centre,
    );
  }

  /// Open chat [chatId] of [project] and bring the chat view to the front.
  void openChat(String machineId, String project, String chatId) {
    openProject(machineId, project);
    state = state.copyWith(
      chatId: () => chatId,
      newChat: false,
      view: SaiView.chat,
    );
  }

  /// Start a new chat in the current project (⌘N). No-op on the inbox.
  void newChat() {
    if (state.project == null) return;
    state = state.copyWith(
      chatId: () => null,
      newChat: true,
      view: SaiView.chat,
    );
  }

  /// A new chat was created as [chatId] (Task 7 calls this after
  /// `chat.new`).
  void chatCreated(String chatId) =>
      state = state.copyWith(chatId: () => chatId, newChat: false);

  /// Bring [view] to the front. Views that live on the computer for now
  /// (or that it doesn't serve) are ignored.
  void setView(SaiView view) {
    final id = state.machineId;
    final m = id == null ? null : ref.read(connectionsProvider).of(id);
    if (!view.availableOn(m)) return;
    state = state.copyWith(
      view: view,
      centre: view == SaiView.chat ? null : view,
    );
  }

  /// Open [path] (relative to the project) in the files view.
  void openFile(String path) => state = state.copyWith(
    file: () => path,
    view: SaiView.files,
    centre: SaiView.files,
  );

  /// Back to the file tree (on a phone, where the tree and the file share
  /// the screen).
  void closeFile() => state = state.copyWith(file: () => null);

  /// Back to the canvas list.
  void closeCanvas() => state = state.copyWith(canvas: () => null);

  /// Open terminal [id] in the terminal view ([ShellState.newTerminal] to
  /// start one).
  void openTerminal(String id) => state = state.copyWith(
    terminal: () => id,
    view: SaiView.terminal,
    centre: SaiView.terminal,
  );

  /// Back to the terminal list.
  void closeTerminal() => state = state.copyWith(terminal: () => null);

  /// Show [path]'s diff in the git view: the staged side or the working
  /// tree's.
  void openDiff(String path, {bool staged = false}) => state = state.copyWith(
    gitPath: () => path,
    gitStaged: staged,
    view: SaiView.git,
    centre: SaiView.git,
  );

  /// Back to the git status.
  void closeDiff() => state = state.copyWith(gitPath: () => null);

  /// Open canvas [name] in the canvas view.
  void openCanvas(String name) => state = state.copyWith(
    canvas: () => name,
    view: SaiView.canvas,
    centre: SaiView.canvas,
  );
}

final shellProvider = NotifierProvider<Shell, ShellState>(Shell.new);

/// Keys of the shell's parts, for tests and goldens.
abstract final class ShellKeys {
  static const root = ValueKey('shell');
  static const topBar = ValueKey('shell-top-bar');
  static const back = ValueKey('shell-back');
  static const menu = ValueKey('shell-menu');
  static const bottomStrip = ValueKey('shell-bottom-strip');
  static const headerViews = ValueKey('shell-header-views');
  static const chatStatus = ValueKey('shell-chat-status');
  static const rail = ValueKey('shell-rail');
  static const railViews = ValueKey('shell-rail-views');
  static ValueKey<String> railTab(SaiView v) =>
      ValueKey('shell-rail-${v.name}');
  static const drawer = ValueKey('shell-drawer');
  static ValueKey<String> section(String name) =>
      ValueKey('shell-section-$name');
  static ValueKey<String> sectionBody(String name) =>
      ValueKey('shell-section-body-$name');
  static const listPane = ValueKey('shell-list-pane');
  static const contentPane = ValueKey('shell-content-pane');
  static const sidebar = ValueKey('shell-sidebar');
  static const centre = ValueKey('shell-centre');
  static const centreTabs = ValueKey('shell-centre-tabs');
  static const chatPane = ValueKey('shell-chat-pane');
  static const switcher = ValueKey('shell-switcher');
  static const shortcuts = ValueKey('shell-shortcuts');
}
