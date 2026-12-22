import 'package:flutter/services.dart';

/// The 9-digit pairing code as the computer shows it: `482 913 557`.
String groupCode(String digits) {
  final b = StringBuffer();
  for (var i = 0; i < digits.length; i++) {
    if (i > 0 && i % 3 == 0) b.write(' ');
    b.write(digits[i]);
  }
  return b.toString();
}

/// Keeps digits only (at most 9), grouped in threes, with the caret after
/// the same digit it followed.
class PairingCodeFormatter extends TextInputFormatter {
  const PairingCodeFormatter();

  static const length = 9;

  static String digitsOf(String s) => s.replaceAll(RegExp(r'[^0-9]'), '');

  @override
  TextEditingValue formatEditUpdate(
    TextEditingValue oldValue,
    TextEditingValue newValue,
  ) {
    var digits = digitsOf(newValue.text);
    if (digits.length > length) digits = digits.substring(0, length);
    final caret = newValue.selection.isValid
        ? newValue.selection.extentOffset.clamp(0, newValue.text.length)
        : newValue.text.length;
    final before = digitsOf(newValue.text.substring(0, caret)).length
        .clamp(0, digits.length);
    final text = groupCode(digits);
    // Position after `before` digits (plus the spaces among them).
    final offset = before == 0 ? 0 : before + (before - 1) ~/ 3;
    return TextEditingValue(
      text: text,
      selection: TextSelection.collapsed(offset: offset),
    );
  }
}
