import 'package:flutter_test/flutter_test.dart';
import 'package:sai_rs/src/rust/api.dart';

import 'support/rust_lib.dart';

void main() {
  setUpAll(initRustForTests);

  test('public_of_roundtrips', () {
    final private = newIdentity();
    expect(private, hasLength(32));
    final public = publicOf(private: private);
    expect(public, hasLength(32));
    expect(publicOf(private: private), public);
    expect(publicOf(private: newIdentity()), isNot(public));
    // A wrong-length key throws rather than crashing the app.
    expect(() => publicOf(private: [1, 2, 3]), throwsA(anything));
  });
}
