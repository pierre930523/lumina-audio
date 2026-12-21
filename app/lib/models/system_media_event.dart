import 'dart:convert';

/// Canonical native OS media control actions emitted by Windows SMTC,
/// macOS Now Playing, and Linux MPRIS via `core_ffi`.
enum SystemMediaAction {
  play,
  pause,
  toggle,
  next,
  previous,
  stop,
  seekBy,
  setPosition,
  raise,
}

class SystemMediaControlEvent {
  final SystemMediaAction action;
  final int? deltaMs;
  final int? positionMs;

  const SystemMediaControlEvent({
    required this.action,
    this.deltaMs,
    this.positionMs,
  });

  static SystemMediaControlEvent? tryParseJson(String raw) {
    final trimmed = raw.trim();
    if (trimmed.isEmpty) return null;
    try {
      final decoded = jsonDecode(trimmed);
      if (decoded is! Map) return null;
      final actionName = decoded['action']?.toString().trim().toLowerCase();
      final action = switch (actionName) {
        'play' => SystemMediaAction.play,
        'pause' => SystemMediaAction.pause,
        'toggle' => SystemMediaAction.toggle,
        'next' => SystemMediaAction.next,
        'previous' => SystemMediaAction.previous,
        'stop' => SystemMediaAction.stop,
        'seek_by' => SystemMediaAction.seekBy,
        'set_position' => SystemMediaAction.setPosition,
        'raise' => SystemMediaAction.raise,
        _ => null,
      };
      if (action == null) return null;
      final deltaMs = (decoded['delta_ms'] as num?)?.toInt();
      final positionMs = (decoded['position_ms'] as num?)?.toInt();
      return SystemMediaControlEvent(
        action: action,
        deltaMs: deltaMs,
        positionMs: positionMs,
      );
    } catch (_) {
      return null;
    }
  }

  @override
  bool operator ==(Object other) {
    if (identical(this, other)) return true;
    return other is SystemMediaControlEvent &&
        other.action == action &&
        other.deltaMs == deltaMs &&
        other.positionMs == positionMs;
  }

  @override
  int get hashCode => Object.hash(action, deltaMs, positionMs);
}
