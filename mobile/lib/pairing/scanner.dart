import 'package:flutter/foundation.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:mobile_scanner/mobile_scanner.dart';

import '../theme/sai_theme.dart';
import '../theme/tokens.g.dart';

/// Builds a camera view that reports the first QR code it reads.
typedef QrScannerBuilder = Widget Function(
  BuildContext context,
  void Function(String text) onCode,
);

/// The camera scanner where there is one (iOS), else null: the pairing
/// screen then offers only the typed code.
final qrScannerProvider = Provider<QrScannerBuilder?>((ref) {
  if (kIsWeb) return null;
  return switch (defaultTargetPlatform) {
    TargetPlatform.iOS || TargetPlatform.android => (
      context,
      onCode,
    ) => CameraQrScanner(onCode: onCode),
    _ => null,
  };
});

/// The camera, reading QR codes only; reports the first code once.
class CameraQrScanner extends StatefulWidget {
  const CameraQrScanner({super.key, required this.onCode});

  final void Function(String text) onCode;

  @override
  State<CameraQrScanner> createState() => _CameraQrScannerState();
}

class _CameraQrScannerState extends State<CameraQrScanner> {
  final _controller = MobileScannerController(
    formats: const [BarcodeFormat.qrCode],
  );
  bool _reported = false;

  @override
  void dispose() {
    _controller.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) => MobileScanner(
    controller: _controller,
    onDetect: (capture) {
      final text = capture.barcodes
          .map((b) => b.rawValue)
          .whereType<String>()
          .firstOrNull;
      if (text == null || _reported) return;
      _reported = true;
      widget.onCode(text);
    },
    errorBuilder: (context, error) {
      final t = SaiTheme.of(context);
      return Center(
        child: Padding(
          padding: const EdgeInsets.all(SaiSpace.m),
          child: Text(
            "The camera isn't available. Type the code instead.",
            textAlign: TextAlign.center,
            style: t.body.copyWith(color: t.colors.muted),
          ),
        ),
      );
    },
  );
}
