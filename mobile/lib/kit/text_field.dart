import 'package:cupertino_ui/cupertino_ui.dart'
    show
        CupertinoTheme,
        CupertinoThemeData,
        cupertinoTextSelectionHandleControls;
import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';

import '../theme/sai_theme.dart';
import '../theme/tokens.g.dart';
import 'kit.dart';

/// A single- or multi-line input: [EditableText] in a hairline box that
/// turns amber when focused, Lilex text, a faint placeholder. Selection
/// handles and the edit menu are the platform's own.
class SaiTextField extends StatefulWidget {
  const SaiTextField({
    super.key,
    required this.controller,
    this.focusNode,
    this.placeholder,
    this.onChanged,
    this.onSubmitted,
    this.keyboardType,
    this.textInputAction,
    this.textCapitalization = TextCapitalization.none,
    this.autocorrect = true,
    this.autofocus = false,
    this.obscureText = false,
    this.maxLines = 1,
    this.minLines,
    this.inputFormatters,
  });

  final TextEditingController controller;
  final FocusNode? focusNode;
  final String? placeholder;
  final ValueChanged<String>? onChanged;
  final ValueChanged<String>? onSubmitted;
  final TextInputType? keyboardType;
  final TextInputAction? textInputAction;
  final TextCapitalization textCapitalization;
  final bool autocorrect;
  final bool autofocus;
  final bool obscureText;

  /// Null grows with the text.
  final int? maxLines;

  /// The least it shows; null starts at [maxLines].
  final int? minLines;
  final List<TextInputFormatter>? inputFormatters;

  @override
  State<SaiTextField> createState() => _SaiTextFieldState();
}

class _SaiTextFieldState extends State<SaiTextField>
    implements TextSelectionGestureDetectorBuilderDelegate {
  FocusNode? _ownFocus;
  FocusNode get _focus => widget.focusNode ?? (_ownFocus ??= FocusNode());

  late final _gestures = TextSelectionGestureDetectorBuilder(delegate: this);

  @override
  final GlobalKey<EditableTextState> editableTextKey = GlobalKey();

  @override
  bool get forcePressEnabled => false;

  @override
  bool get selectionEnabled => true;

  @override
  void initState() {
    super.initState();
    _focus.addListener(_refresh);
  }

  @override
  void didUpdateWidget(SaiTextField old) {
    super.didUpdateWidget(old);
    final was = old.focusNode ?? _ownFocus;
    if (was != _focus) {
      was?.removeListener(_refresh);
      _focus.addListener(_refresh);
    }
  }

  @override
  void dispose() {
    _focus.removeListener(_refresh);
    _ownFocus?.dispose();
    super.dispose();
  }

  void _refresh() => setState(() {});

  // EditableText shows no selection handles unless told to; this is the
  // iOS text field's rule for when they show.
  var _showHandles = false;

  bool _shouldShowHandles(SelectionChangedCause? cause) {
    if (!_gestures.shouldShowSelectionToolbar ||
        !_gestures.shouldShowSelectionHandles) {
      return false;
    }
    if (widget.controller.selection.isCollapsed) return false;
    if (cause == SelectionChangedCause.keyboard) return false;
    if (cause == SelectionChangedCause.stylusHandwriting) return true;
    return widget.controller.text.isNotEmpty;
  }

  void _selectionChanged(TextSelection _, SelectionChangedCause? cause) {
    final show = _shouldShowHandles(cause);
    if (show != _showHandles) setState(() => _showHandles = show);
  }

  bool get _touch => switch (defaultTargetPlatform) {
    TargetPlatform.iOS || TargetPlatform.android => true,
    _ => false,
  };

  @override
  Widget build(BuildContext context) {
    final t = SaiTheme.of(context);
    final c = t.colors;
    final style = t.body;
    final editable = EditableText(
      key: editableTextKey,
      controller: widget.controller,
      focusNode: _focus,
      style: style,
      cursorColor: c.accent,
      backgroundCursorColor: c.faint,
      selectionColor: c.accent.withValues(alpha: 0.35),
      selectionControls: _touch ? cupertinoTextSelectionHandleControls : null,
      contextMenuBuilder: (context, state) =>
          SystemContextMenu.isSupported(context)
          ? SystemContextMenu.editableText(editableTextState: state)
          : const SizedBox.shrink(),
      rendererIgnoresPointer: true,
      showSelectionHandles: _showHandles,
      onSelectionChanged: _selectionChanged,
      keyboardType: widget.keyboardType,
      textInputAction: widget.textInputAction,
      textCapitalization: widget.textCapitalization,
      autocorrect: widget.autocorrect,
      autofocus: widget.autofocus,
      obscureText: widget.obscureText,
      maxLines: widget.maxLines,
      minLines: widget.minLines,
      inputFormatters: widget.inputFormatters,
      keyboardAppearance: c.isDark ? Brightness.dark : Brightness.light,
      onChanged: widget.onChanged,
      onSubmitted: widget.onSubmitted,
    );
    final placeholder = widget.placeholder;
    // The whole box takes taps, not just the text.
    return _gestures.buildGestureDetector(
      behavior: HitTestBehavior.translucent,
      child: DecoratedBox(
        decoration: BoxDecoration(
          color: c.bg,
          border: Border.all(color: _focus.hasFocus ? c.accent : c.line),
          borderRadius: BorderRadius.circular(SaiSpace.radius),
        ),
        child: ConstrainedBox(
          constraints: const BoxConstraints(minHeight: SaiKit.minTouch),
          child: Padding(
            padding: const EdgeInsets.symmetric(
              horizontal: SaiSpace.s,
              vertical: SaiSpace.xs,
            ),
            child: Align(
              alignment: AlignmentDirectional.centerStart,
              heightFactor: 1,
              child: Stack(
                children: [
                  if (placeholder != null)
                    ValueListenableBuilder<TextEditingValue>(
                      valueListenable: widget.controller,
                      builder: (context, value, _) => value.text.isEmpty
                          ? Text(
                              placeholder,
                              maxLines: 1,
                              softWrap: false,
                              overflow: TextOverflow.ellipsis,
                              style: style.copyWith(color: c.faint),
                            )
                          : const SizedBox.shrink(),
                    ),
                  // Data only (draws nothing): the iOS selection handles
                  // paint in CupertinoTheme's selectionHandleColor (system
                  // blue by default, not derived from primaryColor).
                  CupertinoTheme(
                    data: CupertinoThemeData(
                      primaryColor: c.accent,
                      selectionHandleColor: c.accent,
                      brightness: c.isDark ? Brightness.dark : Brightness.light,
                    ),
                    child: editable,
                  ),
                ],
              ),
            ),
          ),
        ),
      ),
    );
  }
}
