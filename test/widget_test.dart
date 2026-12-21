import 'package:flutter_test/flutter_test.dart';
import 'package:ppdesk_mobile/src/viewer_page.dart';

void main() {
  test('fmtId 按 3-3-3 分组', () {
    expect(fmtId('123456789'), '123 456 789');
  });
}
