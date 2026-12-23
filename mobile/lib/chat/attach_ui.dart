/// Attachments on screen: the composer's paperclip and its sheet, the
/// chips of what is being sent, and in the transcript the thumbnails and
/// file chips a message's marker lines stand for.
library;

import 'dart:async';
import 'dart:math' as math;

import 'package:flutter/foundation.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../kit/kit.dart';
import '../layout/views.dart' show PaneRow;
import '../theme/sai_theme.dart';
import '../theme/tokens.g.dart';
import '../link/connections.dart';
import 'attach_sources.dart';
import 'attachments.dart';
import 'cards.dart' show ChatKeys;
import 'image_prep.dart' show fitWithin, imageSizeOf;
import 'markdown.dart';
import 'working.dart';

/// The paperclip before the composer's field: borderless, a full touch
/// target square with the icon at its left, on the transcript's text
/// margin.
class AttachButton extends StatelessWidget {
  const AttachButton({super.key, required this.onTap});

  final VoidCallback? onTap;

  static const width = SaiKit.minTouch;

  @override
  Widget build(BuildContext context) {
    final c = SaiTheme.of(context).colors;
    return SaiPressable(
      key: ChatKeys.attach,
      onTap: onTap,
      label: 'Attach photos or files',
      builder: (context, pressed) => SizedBox(
        width: width,
        height: SaiKit.minTouch,
        child: Align(
          alignment: Alignment.centerLeft,
          child: SaiIcon(
            SaiIcons.paperclip,
            size: SaiIcon.large,
            color: onTap == null
                ? c.faint
                : pressed
                ? c.accent
                : c.muted,
          ),
        ),
      ),
    );
  }
}

/// The sources to attach from: Photo library, Camera (on a phone), Paste
/// (when the clipboard holds an image) and Files. What is picked joins
/// [key]'s chips and starts uploading.
Future<void> showAttachSheet(
  BuildContext context,
  WidgetRef ref,
  AttachmentsKey key,
) async {
  final sources = ref.read(attachSourcesProvider);
  final pending = ref.read(pendingAttachmentsProvider(key).notifier);
  final paste = await sources.clipboardHasImage();
  if (!context.mounted) return;
  Future<List<PickedAttachment>> Function()? chosen;
  Widget row(
    String id,
    IconData icon,
    String title,
    String? detail,
    Future<List<PickedAttachment>> Function() pick,
  ) => Builder(
    builder: (sheet) => SaiRow(
      key: ChatKeys.attachSource(id),
      title: title,
      detail: detail,
      leading: SaiIcon(icon),
      onTap: () {
        chosen = pick;
        Navigator.of(sheet).pop();
      },
    ),
  );
  await showSaiSheet<void>(
    context,
    (sheet) => SaiSheet(
      key: ChatKeys.attachSheet,
      title: 'attach',
      padded: false,
      child: Column(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          row(
            'photos',
            SaiIcons.image,
            'Photo library',
            'up to $maxPhotosPerPick',
            sources.photos,
          ),
          if (sources.hasCamera)
            row('camera', SaiIcons.camera, 'Camera', null, sources.camera),
          if (paste)
            row('paste', SaiIcons.clipboard, 'Paste image', null, () async {
              final p = await sources.clipboardImage();
              return p == null ? const <PickedAttachment>[] : [p];
            }),
          row('files', SaiIcons.file, 'Files', 'any file', sources.files),
        ],
      ),
    ),
  );
  final pick = chosen;
  if (pick == null) return;
  try {
    final picked = await pick();
    if (picked.isNotEmpty) pending.add(picked);
  } catch (e) {
    // Refused access, no camera: nothing picked.
    debugPrint('sai attachments: pick failed: $e');
  }
}

/// A byte count for a chip: `84 KB`, `2.1 MB`.
String fmtBytes(int n) => n < 1000
    ? '$n B'
    : n < 1000000
    ? '${(n / 1000).round()} KB'
    : '${(n / 1000000).toStringAsFixed(1)} MB';

/// The attachments waiting above the composer, in one scrolling row. A
/// chip that fails scrolls into view, and the first failure's full error
/// shows under the row (it is why Send is off).
class AttachmentChips extends ConsumerStatefulWidget {
  const AttachmentChips({super.key, required this.attachments});

  final AttachmentsKey attachments;

  static const height = SaiKit.minTouch;

  @override
  ConsumerState<AttachmentChips> createState() => _AttachmentChipsState();
}

class _AttachmentChipsState extends ConsumerState<AttachmentChips> {
  final _keys = <int, GlobalKey>{};

  /// Failed chips already brought into view.
  final _shown = <int>{};

  void _reveal(int id) => WidgetsBinding.instance.addPostFrameCallback((_) {
    final c = _keys[id]?.currentContext;
    if (c == null || !c.mounted) return;
    unawaited(
      Scrollable.ensureVisible(
        c,
        duration: const Duration(milliseconds: 150),
        alignmentPolicy: ScrollPositionAlignmentPolicy.keepVisibleAtEnd,
      ),
    );
  });

  @override
  Widget build(BuildContext context) {
    final t = SaiTheme.of(context);
    final list = ref.watch(pendingAttachmentsProvider(widget.attachments));
    final ctl = ref.read(
      pendingAttachmentsProvider(widget.attachments).notifier,
    );
    if (list.isEmpty) return const SizedBox.shrink();
    _keys.removeWhere((id, _) => !list.any((a) => a.id == id));
    // A chip that just failed scrolls into view (once per failure).
    _shown.removeWhere(
      (id) => !list.any((a) => a.id == id && a.state == UploadState.failed),
    );
    for (final a in list) {
      if (a.state == UploadState.failed && _shown.add(a.id)) _reveal(a.id);
    }
    final failed = list.where((a) => a.state == UploadState.failed).firstOrNull;
    return Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        SizedBox(
          key: ChatKeys.attachChips,
          height: AttachmentChips.height,
          // A few chips: all built, so a failed one can be scrolled to.
          child: SingleChildScrollView(
            scrollDirection: Axis.horizontal,
            child: Row(
              children: [
                for (final (i, a) in list.indexed) ...[
                  if (i > 0) const SizedBox(width: SaiSpace.xs),
                  KeyedSubtree(
                    key: _keys.putIfAbsent(a.id, GlobalKey.new),
                    child: _Chip(
                      key: ChatKeys.attachChip(a.id),
                      a: a,
                      onRemove: () => ctl.remove(a.id),
                      onRetry: () => ctl.retry(a.id),
                    ),
                  ),
                ],
              ],
            ),
          ),
        ),
        if (failed != null)
          Padding(
            key: ChatKeys.attachError,
            padding: const EdgeInsets.only(top: SaiSpace.xxs),
            child: Text(
              '${failed.name}: ${failed.error ?? 'not uploaded'}. '
              '${failed.canRetry ? 'Retry or remove it' : 'Remove it'} '
              'to send.',
              style: t.caption.copyWith(color: t.colors.red),
            ),
          ),
      ],
    );
  }
}

class _Chip extends StatefulWidget {
  const _Chip({
    super.key,
    required this.a,
    required this.onRemove,
    required this.onRetry,
  });

  final PendingAttachment a;
  final VoidCallback onRemove;
  final VoidCallback onRetry;

  @override
  State<_Chip> createState() => _ChipState();
}

class _ChipState extends State<_Chip> {
  /// When this chip started its current upload: drives the spinner.
  late DateTime _since = DateTime.now();

  @override
  void didUpdateWidget(_Chip old) {
    super.didUpdateWidget(old);
    if (old.a.state != widget.a.state) _since = DateTime.now();
  }

  @override
  Widget build(BuildContext context) {
    final t = SaiTheme.of(context);
    final c = t.colors;
    final a = widget.a;
    final failed = a.state == UploadState.failed;
    final busy =
        a.state == UploadState.preparing || a.state == UploadState.uploading;
    final dpr = MediaQuery.devicePixelRatioOf(context);
    const thumb = 30.0;
    final status = switch (a.state) {
      UploadState.preparing => ('preparing…', c.faint),
      UploadState.uploading => ('uploading…', c.faint),
      UploadState.done => (fmtBytes(a.bytes.length), c.faint),
      // The full reason shows under the row.
      UploadState.failed => ('not uploaded', c.red),
    };
    return DecoratedBox(
      decoration: BoxDecoration(
        color: c.raised,
        border: Border.all(color: failed ? c.red : c.line),
        borderRadius: BorderRadius.circular(SaiSpace.radius),
      ),
      child: Padding(
        padding: const EdgeInsets.only(left: (SaiKit.minTouch - thumb) / 2),
        child: Row(
          mainAxisSize: MainAxisSize.min,
          children: [
            SizedBox.square(
              dimension: thumb,
              child: a.kind == AttachKind.image
                  ? ClipRRect(
                      borderRadius: BorderRadius.circular(SaiSpace.radius),
                      child: Image.memory(
                        a.bytes,
                        fit: BoxFit.cover,
                        cacheWidth: (thumb * dpr).round(),
                        gaplessPlayback: true,
                        errorBuilder: (_, _, _) => Center(
                          child: SaiIcon(SaiIcons.image, color: c.faint),
                        ),
                      ),
                    )
                  : Center(child: SaiIcon(SaiIcons.file, color: c.muted)),
            ),
            const SizedBox(width: SaiSpace.s),
            ConstrainedBox(
              constraints: const BoxConstraints(maxWidth: 112),
              child: Column(
                mainAxisSize: MainAxisSize.min,
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  Text(
                    a.name,
                    maxLines: 1,
                    softWrap: false,
                    overflow: TextOverflow.ellipsis,
                    style: t.caption.copyWith(color: c.body),
                  ),
                  Text(
                    status.$1,
                    maxLines: 1,
                    softWrap: false,
                    overflow: TextOverflow.ellipsis,
                    style: t.caption.copyWith(color: status.$2),
                  ),
                ],
              ),
            ),
            if (busy)
              SizedBox(
                width: 28,
                child: Center(
                  child: TurnClock(
                    started: _since,
                    builder: (context, elapsed) => SpinnerGlyph(
                      frame: spinnerStep(elapsed),
                      color: c.accent,
                      size: 11,
                    ),
                  ),
                ),
              )
            else if (failed && a.canRetry)
              _ChipButton(
                key: ChatKeys.attachRetry(a.id),
                icon: SaiIcons.retry,
                color: c.red,
                label: 'Upload again',
                onTap: widget.onRetry,
              ),
            _ChipButton(
              key: ChatKeys.attachRemove(a.id),
              icon: SaiIcons.close,
              color: c.faint,
              label: 'Remove ${a.name}',
              onTap: widget.onRemove,
            ),
          ],
        ),
      ),
    );
  }
}

class _ChipButton extends StatelessWidget {
  const _ChipButton({
    super.key,
    required this.icon,
    required this.color,
    required this.label,
    required this.onTap,
  });

  final IconData icon;
  final Color color;
  final String label;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final c = SaiTheme.of(context).colors;
    return SaiPressable(
      onTap: onTap,
      label: label,
      builder: (context, pressed) => SizedBox(
        width: SaiKit.minTouch,
        child: Center(child: SaiIcon(icon, color: pressed ? c.fg : color)),
      ),
    );
  }
}

// ---------------------------------------------------------------------------
// In the transcript.

/// A user message: its text, then what it carries (marker lines split
/// out): images as thumbnails, files as chips.
class MessageBody extends StatelessWidget {
  const MessageBody({
    super.key,
    required this.text,
    required this.machineId,
    this.color,
    this.dense = false,
  });

  final String text;
  final String machineId;
  final Color? color;
  final bool dense;

  @override
  Widget build(BuildContext context) {
    final (body, atts) = splitAttachments(text);
    final shown = body.trim();
    if (atts.isEmpty) return SaiMarkdown(shown, color: color);
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        if (shown.isNotEmpty) ...[
          SaiMarkdown(shown, color: color),
          const SizedBox(height: SaiSpace.xs),
        ],
        AttachmentStrip(machineId: machineId, refs: atts, dense: dense),
      ],
    );
  }
}

/// A message's attachments: images first as thumbnails, then file chips.
class AttachmentStrip extends StatelessWidget {
  const AttachmentStrip({
    super.key,
    required this.machineId,
    required this.refs,
    this.dense = false,
  });

  final String machineId;
  final List<AttachmentRef> refs;
  final bool dense;

  @override
  Widget build(BuildContext context) {
    final height = dense ? 72.0 : 96.0;
    return Wrap(
      spacing: SaiSpace.xs,
      runSpacing: SaiSpace.xs,
      children: [
        for (final r in refs)
          if (r.isImage)
            Thumbnail(
              key: ChatKeys.thumb(r.path),
              machineId: machineId,
              attachment: r,
              height: height,
            ),
        for (final r in refs)
          if (!r.isImage) _FileTag(name: r.name),
      ],
    );
  }
}

class _FileTag extends StatelessWidget {
  const _FileTag({required this.name});

  final String name;

  @override
  Widget build(BuildContext context) {
    final t = SaiTheme.of(context);
    final c = t.colors;
    return DecoratedBox(
      decoration: BoxDecoration(
        border: Border.all(color: c.line),
        borderRadius: BorderRadius.circular(SaiSpace.radius),
      ),
      child: Padding(
        padding: const EdgeInsets.symmetric(
          horizontal: SaiSpace.s,
          vertical: SaiSpace.xxs,
        ),
        child: Row(
          mainAxisSize: MainAxisSize.min,
          children: [
            SaiIcon(SaiIcons.file, color: c.muted),
            const SizedBox(width: SaiSpace.xs),
            Flexible(
              child: Text(
                name,
                maxLines: 1,
                softWrap: false,
                overflow: TextOverflow.ellipsis,
                style: t.caption.copyWith(color: c.body),
              ),
            ),
          ],
        ),
      ),
    );
  }
}

/// An image a message carries, [height] tall: from this phone's bytes if
/// it sent it, else fetched from the computer once and kept in memory.
/// Tap to see it full screen.
class Thumbnail extends ConsumerStatefulWidget {
  const Thumbnail({
    super.key,
    required this.machineId,
    required this.attachment,
    required this.height,
  });

  final String machineId;
  final AttachmentRef attachment;
  final double height;

  @override
  ConsumerState<Thumbnail> createState() => _ThumbnailState();
}

class _ThumbnailState extends ConsumerState<Thumbnail> {
  Uint8List? _bytes;
  (int, int)? _size;
  bool _failed = false;

  void _have(Uint8List? b) {
    _bytes = b;
    _size = b == null ? null : imageSizeOf(b);
  }

  @override
  void initState() {
    super.initState();
    _fetch();
  }

  @override
  void didUpdateWidget(Thumbnail old) {
    super.didUpdateWidget(old);
    if (old.attachment != widget.attachment ||
        old.machineId != widget.machineId) {
      _bytes = null;
      _failed = false;
      _fetch();
    }
  }

  /// The computer said it won't give it: no retry.
  bool get _forGood => ref
      .read(attachmentCacheProvider)
      .failedForGood(widget.machineId, widget.attachment.path);

  void _retry() {
    if (!mounted || _bytes != null || !_failed || _forGood) return;
    setState(() => _failed = false);
    _fetch();
  }

  void _fetch() {
    final cache = ref.read(attachmentCacheProvider);
    final path = widget.attachment.path;
    _have(cache.peek(widget.machineId, path));
    if (_bytes != null) return;
    if (_forGood) {
      _failed = true;
      return;
    }
    unawaited(
      cache.load(widget.machineId, path).then((b) {
        if (!mounted || widget.attachment.path != path) return;
        setState(() {
          _have(b);
          _failed = b == null;
        });
      }),
    );
  }

  @override
  Widget build(BuildContext context) {
    // Failed while the computer was away: ask again once it's back.
    ref.listen(
      connectionsProvider.select((cs) {
        final m = cs.of(widget.machineId);
        final up = m?.state == ConnState.lan || m?.state == ConnState.relay;
        return up ? m?.link : null;
      }),
      (before, now) {
        if (now != null && !identical(before, now)) _retry();
      },
    );
    final t = SaiTheme.of(context);
    final c = t.colors;
    final h = widget.height;
    final bytes = _bytes;
    final dpr = MediaQuery.devicePixelRatioOf(context);
    final Widget inner;
    if (bytes == null) {
      inner = SizedBox(
        width: h * 1.25,
        height: h,
        child: Column(
          mainAxisAlignment: MainAxisAlignment.center,
          children: [
            // Failed for now: tap to ask again.
            SaiIcon(
              _failed && !_forGood ? SaiIcons.retry : SaiIcons.image,
              color: c.faint,
            ),
            if (_failed)
              Padding(
                padding: const EdgeInsets.symmetric(
                  horizontal: SaiSpace.xs,
                  vertical: SaiSpace.xxs,
                ),
                child: Text(
                  widget.attachment.name,
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: t.caption.copyWith(color: c.faint),
                ),
              ),
          ],
        ),
      );
    } else {
      // Its exact box from the header, before it decodes.
      final box = fitWithin(_size ?? (1, 1), math.max(h * 2.5, 160), h);
      inner = SizedBox.fromSize(
        size: box,
        child: Image.memory(
          bytes,
          width: box.width,
          height: box.height,
          fit: BoxFit.contain,
          cacheHeight: (box.height * dpr).round(),
          gaplessPlayback: true,
          errorBuilder: (_, _, _) => SizedBox(
            width: h,
            height: h,
            child: Center(child: SaiIcon(SaiIcons.image, color: c.faint)),
          ),
        ),
      );
    }
    return SaiPressable(
      onTap: bytes != null
          ? () => unawaited(
              showImageViewer(context, bytes, widget.attachment.name),
            )
          : _failed && !_forGood
          ? _retry
          : null,
      button: false,
      minHeight: 0,
      label: widget.attachment.name,
      builder: (context, pressed) => DecoratedBox(
        position: DecorationPosition.foreground,
        decoration: BoxDecoration(
          border: Border.all(color: pressed ? c.accent : c.line),
          borderRadius: BorderRadius.circular(SaiSpace.radius),
        ),
        child: ClipRRect(
          borderRadius: BorderRadius.circular(SaiSpace.radius),
          child: ColoredBox(color: c.raised, child: inner),
        ),
      ),
    );
  }
}

/// [bytes] full screen over the page, pinch to zoom; × or back closes it.
Future<void> showImageViewer(
  BuildContext context,
  Uint8List bytes,
  String name,
) => Navigator.of(context).push<void>(
  PageRouteBuilder<void>(
    opaque: true,
    transitionDuration: const Duration(milliseconds: 120),
    reverseTransitionDuration: const Duration(milliseconds: 100),
    pageBuilder: (context, _, _) => _ImageViewer(bytes: bytes, name: name),
    transitionsBuilder: (context, animation, _, child) =>
        FadeTransition(opacity: animation, child: child),
  ),
);

class _ImageViewer extends StatelessWidget {
  const _ImageViewer({required this.bytes, required this.name});

  final Uint8List bytes;
  final String name;

  @override
  Widget build(BuildContext context) {
    final t = SaiTheme.of(context);
    final c = t.colors;
    return ColoredBox(
      key: ChatKeys.imageViewer,
      color: c.bg,
      child: SafeArea(
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            PaneRow(
              children: [
                Expanded(
                  child: Text(
                    name,
                    maxLines: 1,
                    softWrap: false,
                    overflow: TextOverflow.ellipsis,
                    style: t.caption.copyWith(color: c.muted),
                  ),
                ),
                SaiPressable(
                  key: ChatKeys.imageViewerClose,
                  label: 'Close',
                  onTap: () => Navigator.of(context).pop(),
                  builder: (context, pressed) => SizedBox(
                    width: SaiKit.minTouch,
                    child: Center(
                      child: SaiIcon(
                        SaiIcons.close,
                        size: SaiIcon.large,
                        color: pressed ? c.fg : c.muted,
                      ),
                    ),
                  ),
                ),
              ],
            ),
            const Hairline(),
            Expanded(
              child: InteractiveViewer(
                maxScale: 6,
                child: Center(child: Image.memory(bytes, fit: BoxFit.contain)),
              ),
            ),
          ],
        ),
      ),
    );
  }
}
