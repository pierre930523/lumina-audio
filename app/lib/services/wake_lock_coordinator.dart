import 'dart:async';

import 'package:flutter/foundation.dart';

import '../models/playback_state.dart';
import 'audio_service.dart';
import 'desktop_window_controller.dart';
import 'ui_scale_controller.dart';

/// Native wake-lock mode matching `lumina_wake_lock_set_mode(int32)` C-ABI.
enum WakeLockMode {
  none(0),
  system(1),
  display(2);

  final int code;
  const WakeLockMode(this.code);
}

/// Non-RT coordinator driving native OS wake locks from playback status,
/// window focus/fullscreen/tray state, Now Playing expansion, and user prefs.
class WakeLockCoordinator {
  final AudioService audioService;
  final DesktopWindowController windowController;
  final UiScaleController scaleController;
  final ValueListenable<bool> isNowPlayingExpandedNotifier;

  StreamSubscription<PlaybackState>? _playbackSub;
  bool _isPlaying;
  bool _isClosing = false;
  bool _disposed = false;
  WakeLockMode _currentMode = WakeLockMode.none;

  WakeLockCoordinator({
    required this.audioService,
    required this.windowController,
    required this.scaleController,
    required this.isNowPlayingExpandedNotifier,
  }) : _isPlaying = audioService.currentState.status == PlaybackStatus.playing {
    _playbackSub = audioService.stateStream.listen(_onPlaybackState);
    windowController.isFocusedNotifier.addListener(_sync);
    windowController.isFullScreenNotifier.addListener(_sync);
    windowController.isHiddenToTrayNotifier.addListener(_sync);
    scaleController.addListener(_sync);
    isNowPlayingExpandedNotifier.addListener(_sync);
    _sync();
  }

  WakeLockMode get currentMode => _currentMode;

  static WakeLockMode computeDesiredMode({
    required bool isPlaying,
    required bool preventSleepEnabled,
    required bool keepDisplayAwakeEnabled,
    required bool windowFocused,
    required bool isFullScreen,
    required bool isNowPlayingExpanded,
    required bool isHiddenToTray,
    required bool isClosing,
  }) {
    if (!isPlaying || isHiddenToTray || isClosing) {
      return WakeLockMode.none;
    }
    if (keepDisplayAwakeEnabled &&
        windowFocused &&
        (isFullScreen || isNowPlayingExpanded)) {
      return WakeLockMode.display;
    }
    if (preventSleepEnabled) {
      return WakeLockMode.system;
    }
    return WakeLockMode.none;
  }

  void _onPlaybackState(PlaybackState state) {
    if (_disposed || _isClosing) return;
    _isPlaying = state.status == PlaybackStatus.playing;
    _sync();
  }

  void _sync() {
    if (_disposed || _isClosing) return;
    final next = computeDesiredMode(
      isPlaying: _isPlaying,
      preventSleepEnabled: scaleController.preventSleepWhilePlaying,
      keepDisplayAwakeEnabled: scaleController.keepScreenAwakeFullscreen,
      windowFocused: windowController.isFocusedNotifier.value,
      isFullScreen: windowController.isFullScreenNotifier.value,
      isNowPlayingExpanded: isNowPlayingExpandedNotifier.value,
      isHiddenToTray: windowController.isHiddenToTrayNotifier.value,
      isClosing: _isClosing,
    );
    if (next == _currentMode) return;
    _currentMode = next;
    audioService.setWakeLockMode(next.code);
  }

  void releaseForExit() {
    if (_disposed || _isClosing) return;
    _isClosing = true;
    _currentMode = WakeLockMode.none;
    audioService.setWakeLockMode(WakeLockMode.none.code);
  }

  void dispose() {
    if (_disposed) return;
    _disposed = true;
    _isClosing = true;
    _playbackSub?.cancel();
    _playbackSub = null;
    windowController.isFocusedNotifier.removeListener(_sync);
    windowController.isFullScreenNotifier.removeListener(_sync);
    windowController.isHiddenToTrayNotifier.removeListener(_sync);
    scaleController.removeListener(_sync);
    isNowPlayingExpandedNotifier.removeListener(_sync);
    if (_currentMode != WakeLockMode.none) {
      _currentMode = WakeLockMode.none;
      audioService.setWakeLockMode(WakeLockMode.none.code);
    }
  }
}
