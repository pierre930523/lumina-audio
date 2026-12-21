import 'dart:io';

import 'package:flutter/foundation.dart';

/// Severity levels for [StreamingLogger].
enum StreamingLogLevel { debug, info, warn, error, off }

/// Optional callback sink for routing streaming logs (e.g. tests or telemetry).
typedef StreamingLogSink = void Function(
  StreamingLogLevel level,
  String tag,
  String message,
);

/// Lightweight leveled logger for `app/lib/services/streaming/`.
///
/// Defaults:
/// - Release builds: [StreamingLogLevel.off] (zero console noise).
/// - `FLUTTER_TEST` runs: [StreamingLogLevel.error] (keeps failure traces,
///   silences routine debug/info/warn chatter).
/// - Debug/Profile app runs: [StreamingLogLevel.info].
class StreamingLogger {
  StreamingLogger._();

  static final bool _isTestEnv = Platform.environment.containsKey('FLUTTER_TEST');
  static StreamingLogLevel? _minLevelOverride;

  /// Optional custom sink overriding [debugPrint] output.
  static StreamingLogSink? sink;

  /// Default minimum level derived from build mode and test environment.
  static StreamingLogLevel get defaultMinLevel {
    if (kReleaseMode) return StreamingLogLevel.off;
    if (_isTestEnv) return StreamingLogLevel.error;
    return StreamingLogLevel.info;
  }

  /// Effective minimum log level.
  static StreamingLogLevel get minLevel => _minLevelOverride ?? defaultMinLevel;

  static set minLevel(StreamingLogLevel level) => _minLevelOverride = level;

  @visibleForTesting
  static void reset() {
    _minLevelOverride = null;
    sink = null;
  }

  static void log(StreamingLogLevel level, String tag, String message) {
    if (level == StreamingLogLevel.off || level.index < minLevel.index) {
      return;
    }
    final customSink = sink;
    if (customSink != null) {
      customSink(level, tag, message);
      return;
    }
    debugPrint(tag.isEmpty ? message : '[$tag] $message');
  }

  static void debug(String tag, String message) =>
      log(StreamingLogLevel.debug, tag, message);

  static void info(String tag, String message) =>
      log(StreamingLogLevel.info, tag, message);

  static void warn(String tag, String message) =>
      log(StreamingLogLevel.warn, tag, message);

  static void error(String tag, String message) =>
      log(StreamingLogLevel.error, tag, message);
}
