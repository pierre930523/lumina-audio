import 'package:flutter/foundation.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:lumina_app/services/streaming/streaming_logger.dart';

void main() {
  tearDown(StreamingLogger.reset);

  test('defaults to error level in FLUTTER_TEST environment', () {
    expect(StreamingLogger.defaultMinLevel, StreamingLogLevel.error);
    expect(StreamingLogger.minLevel, StreamingLogLevel.error);

    final printed = <String>[];
    final orig = debugPrint;
    debugPrint = (String? message, {int? wrapWidth}) {
      if (message != null) printed.add(message);
    };
    addTearDown(() => debugPrint = orig);

    StreamingLogger.debug('Test', 'debug msg');
    StreamingLogger.info('Test', 'info msg');
    StreamingLogger.warn('Test', 'warn msg');
    StreamingLogger.error('Test', 'error msg');

    expect(printed, <String>['[Test] error msg']);
  });

  test('filters messages strictly according to configured minLevel', () {
    final captured = <(StreamingLogLevel, String, String)>[];
    StreamingLogger.sink = (level, tag, message) {
      captured.add((level, tag, message));
    };

    StreamingLogger.minLevel = StreamingLogLevel.warn;
    StreamingLogger.debug('Tag', 'd');
    StreamingLogger.info('Tag', 'i');
    StreamingLogger.warn('Tag', 'w');
    StreamingLogger.error('Tag', 'e');
    expect(
      captured,
      <(StreamingLogLevel, String, String)>[
        (StreamingLogLevel.warn, 'Tag', 'w'),
        (StreamingLogLevel.error, 'Tag', 'e'),
      ],
    );

    captured.clear();
    StreamingLogger.minLevel = StreamingLogLevel.off;
    StreamingLogger.error('Tag', 'suppressed');
    expect(captured, isEmpty);

    captured.clear();
    StreamingLogger.minLevel = StreamingLogLevel.debug;
    StreamingLogger.debug('Tag', 'visible');
    StreamingLogger.log(StreamingLogLevel.off, 'Tag', 'never');
    expect(
      captured,
      <(StreamingLogLevel, String, String)>[
        (StreamingLogLevel.debug, 'Tag', 'visible'),
      ],
    );
  });

  test('formats tagged and untagged messages cleanly via debugPrint', () {
    final printed = <String>[];
    final orig = debugPrint;
    debugPrint = (String? message, {int? wrapWidth}) {
      if (message != null) printed.add(message);
    };
    addTearDown(() => debugPrint = orig);

    StreamingLogger.minLevel = StreamingLogLevel.debug;
    StreamingLogger.debug('', 'plain message');
    StreamingLogger.info('Stream', 'tagged message');

    expect(printed, <String>['plain message', '[Stream] tagged message']);
  });
}
