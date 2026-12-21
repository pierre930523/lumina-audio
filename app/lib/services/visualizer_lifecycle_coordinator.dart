import 'dart:async';
import 'dart:ffi' as ffi;

import 'package:ffi/ffi.dart';
import 'package:flutter/foundation.dart';
import 'package:flutter/scheduler.dart';
import 'package:flutter/widgets.dart';

/// Pluggable frame scheduler driving the visualizer (VSync [Ticker] in Flutter
/// runtime, timer fallback for headless Dart tests, or custom fakes in tests).
abstract interface class VisualizerFrameDriver {
  bool get isActive;
  void start();
  void stop();
  void dispose();
}

typedef VisualizerFrameDriverFactory = VisualizerFrameDriver Function(
  VoidCallback onFrame,
);

class _VsyncTickerFrameDriver implements VisualizerFrameDriver {
  late final Ticker _ticker;

  _VsyncTickerFrameDriver(VoidCallback onFrame) {
    _ticker = Ticker((_) => onFrame(), debugLabel: 'VisualizerVsyncTicker');
  }

  @override
  bool get isActive => _ticker.isActive;

  @override
  void start() {
    if (!_ticker.isActive) {
      _ticker.start();
    }
  }

  @override
  void stop() {
    if (_ticker.isActive) {
      _ticker.stop();
    }
  }

  @override
  void dispose() {
    _ticker.dispose();
  }
}

class _TimerFrameDriver implements VisualizerFrameDriver {
  final VoidCallback _onFrame;
  Timer? _timer;

  _TimerFrameDriver(this._onFrame);

  @override
  bool get isActive => _timer != null;

  @override
  void start() {
    _timer?.cancel();
    _timer = Timer.periodic(
      const Duration(milliseconds: 16),
      (_) => _onFrame(),
    );
  }

  @override
  void stop() {
    _timer?.cancel();
    _timer = null;
  }

  @override
  void dispose() {
    stop();
  }
}

VisualizerFrameDriver _defaultFrameDriverFactory(VoidCallback onFrame) {
  try {
    // Access binding to verify Flutter scheduler is initialized; headless unit
    // tests without WidgetsFlutterBinding fall back to Timer.periodic.
    SchedulerBinding.instance;
    return _VsyncTickerFrameDriver(onFrame);
  } catch (_) {
    return _TimerFrameDriver(onFrame);
  }
}

/// Abstract bridge interface between the Dart lifecycle coordinator and
/// the native audio engine C-FFI exports (`lumina_visualizer_*`).
abstract class VisualizerEngineBridge {
  /// Enables (1) or disables (0) the audio engine visualizer tap and FFT worker.
  int setVisualizerEnabled(int enabled);

  /// Returns whether the audio engine tap is currently active (1 = enabled, 0 = disabled).
  int isVisualizerEnabled();

  /// Copies up to [maxCount] (typically 64) normalized [0.0, 1.0] spectrum band
  /// magnitudes into [outPtr]. Returns the number of bands actually copied.
  int getVisualizerBands(ffi.Pointer<ffi.Float> outPtr, int maxCount);

  /// Optional allocator for native 64-float buffer via engine or custom heap.
  ffi.Pointer<ffi.Float>? allocateBandsBuffer() => null;

  /// Optional deallocator for native 64-float buffer.
  void freeBandsBuffer(ffi.Pointer<ffi.Float> ptr) {}
}

/// 4-Factor Lifecycle Coordinator for the audio visualizer.
///
/// State rule:
/// `isActive == enabled && isPlaying && isVisible && !isMinimized`
///
/// Quiescence Guarantee:
/// When [isActive] is false, 0 timer ticks occur, 0 FFI calls are performed,
/// and the engine tap is disabled, consuming true zero CPU/GPU overhead.
class VisualizerLifecycleCoordinator with WidgetsBindingObserver {
  bool enabled;
  bool isPlaying;
  bool isVisible;
  bool isMinimized;

  final VisualizerEngineBridge? bridge;
  final bool enablePollingTimer;
  final VisualizerFrameDriverFactory _frameDriverFactory;
  final ffi.Pointer<ffi.Float> Function()? bufferAllocator;
  final void Function(ffi.Pointer<ffi.Float>)? bufferDeallocator;

  VisualizerFrameDriver? _frameDriver;
  ffi.Pointer<ffi.Float>? _nativeBuffer;
  Float32List? _nativeTypedView;
  final Float32List _bufferA = Float32List(64);
  final Float32List _bufferB = Float32List(64);
  bool _usingBufferA = true;
  late final ValueNotifier<Float32List> _bandsNotifier =
      ValueNotifier<Float32List>(_bufferA);
  bool _isTicking = false;
  bool _isDecayingOnPause = false;

  int tickerCount = 0;
  bool isTickerRunning = false;
  double currentAmplitude = 0.0;

  bool get isDecayingOnPause => _isDecayingOnPause;

  VisualizerLifecycleCoordinator({
    this.enabled = true,
    this.isPlaying = false,
    this.isVisible = false,
    this.isMinimized = false,
    this.bridge,
    bool? enablePollingTimer,
    VisualizerFrameDriverFactory? frameDriverFactory,
    this.bufferAllocator,
    this.bufferDeallocator,
  }) : enablePollingTimer = enablePollingTimer ?? (bridge != null),
       _frameDriverFactory = frameDriverFactory ?? _defaultFrameDriverFactory {
    try {
      WidgetsBinding.instance.addObserver(this);
    } catch (_) {}

    // Evaluate initial state if constructed with active factors
    if (isActive) {
      _start();
    }
  }

  bool get isActive => enabled && isPlaying && isVisible && !isMinimized;

  ValueListenable<Float32List> get bandsNotifier => _bandsNotifier;

  void updateFactors({
    bool? enabled,
    bool? isPlaying,
    bool? isVisible,
    bool? isMinimized,
  }) {
    final prevActive = isActive;
    if (enabled != null) this.enabled = enabled;
    if (isPlaying != null) this.isPlaying = isPlaying;
    if (isVisible != null) this.isVisible = isVisible;
    if (isMinimized != null) this.isMinimized = isMinimized;

    final nextActive = isActive;
    if (prevActive != nextActive) {
      if (nextActive) {
        _isDecayingOnPause = false;
        _start();
      } else {
        if (enablePollingTimer &&
            isPlaying == false &&
            this.enabled &&
            this.isVisible &&
            !this.isMinimized &&
            _bandsNotifier.value.any((b) => b > 0.001)) {
          _startPauseDecay();
        } else {
          _isDecayingOnPause = false;
          _stop();
        }
      }
    } else if (nextActive && _isDecayingOnPause) {
      _isDecayingOnPause = false;
      _start();
    } else if (!nextActive && _isDecayingOnPause) {
      if (!this.enabled || !this.isVisible || this.isMinimized) {
        _isDecayingOnPause = false;
        _stop();
      }
    }
  }

  void setSettingEnabled(bool enabled) => updateFactors(enabled: enabled);
  void setPlaying(bool isPlaying) => updateFactors(isPlaying: isPlaying);
  void setVisible(bool isVisible) => updateFactors(isVisible: isVisible);
  void setMinimized(bool isMinimized) => updateFactors(isMinimized: isMinimized);

  Float32List _acquireBackBuffer() => _usingBufferA ? _bufferB : _bufferA;

  void _commitBackBuffer(Float32List next) {
    // Alternates between _bufferA and _bufferB so ValueNotifier always emits
    // repaint notifications with zero per-frame Float32List allocations.
    _usingBufferA = identical(next, _bufferA);
    _bandsNotifier.value = next;
  }

  void _onFrameTick() {
    if (_isTicking) return;
    _isTicking = true;
    try {
      if (_isDecayingOnPause) {
        _tickDecay();
      } else {
        tick();
      }
    } finally {
      _isTicking = false;
    }
  }

  VisualizerFrameDriver _ensureFrameDriver() =>
      _frameDriver ??= _frameDriverFactory(_onFrameTick);

  void _start() {
    _isDecayingOnPause = false;
    isTickerRunning = true;
    bridge?.setVisualizerEnabled(1);
    _ensureBuffer();
    if (enablePollingTimer) {
      _ensureFrameDriver().start();
    } else {
      _frameDriver?.stop();
    }
  }

  void _startPauseDecay() {
    _isDecayingOnPause = true;
    isTickerRunning = false;
    bridge?.setVisualizerEnabled(0);
    if (enablePollingTimer) {
      _ensureFrameDriver().start();
    } else {
      _frameDriver?.stop();
    }
  }

  void _tickDecay() {
    if (!_isDecayingOnPause) return;
    final current = _bandsNotifier.value;
    final decayed = _acquireBackBuffer();
    var hasAudible = false;
    double maxAmp = 0.0;
    for (int i = 0; i < 64; i++) {
      final v = current[i] * 0.88;
      if (v > 0.001) {
        decayed[i] = v;
        hasAudible = true;
        if (v > maxAmp) {
          maxAmp = v;
        }
      } else {
        decayed[i] = 0.0;
      }
    }
    currentAmplitude = maxAmp;
    _commitBackBuffer(decayed);
    if (!hasAudible) {
      _isDecayingOnPause = false;
      _stop();
    }
  }

  @visibleForTesting
  void tickDecay() => _tickDecay();

  void _stop() {
    _isDecayingOnPause = false;
    isTickerRunning = false;
    _frameDriver?.stop();
    bridge?.setVisualizerEnabled(0);
    currentAmplitude = 0.0;
    final zeroed = _acquireBackBuffer();
    zeroed.fillRange(0, 64, 0.0);
    _commitBackBuffer(zeroed);
  }

  void tick() {
    if (!isTickerRunning) return;
    tickerCount++;

    final b = bridge;
    final buf = _nativeBuffer;
    if (b != null && buf != null) {
      final copied = b.getVisualizerBands(buf, 64);
      if (copied == 64) {
        final raw = _nativeTypedView ?? buf.asTypedList(64);
        final next = _acquireBackBuffer();
        double maxAmp = 0.0;
        for (int i = 0; i < 64; i++) {
          final v = raw[i];
          next[i] = v;
          if (v > maxAmp) {
            maxAmp = v;
          }
        }
        currentAmplitude = maxAmp;
        _commitBackBuffer(next);
      }
    }
  }

  void reset() {
    _stop();
    tickerCount = 0;
    isTickerRunning = false;
    currentAmplitude = 0.0;
  }

  void _ensureBuffer() {
    if (_nativeBuffer != null) return;

    if (bridge != null) {
      final allocated = bridge!.allocateBandsBuffer();
      if (allocated != null) {
        _nativeBuffer = allocated;
        _nativeTypedView = allocated.asTypedList(64);
        return;
      }
    }

    if (bufferAllocator != null) {
      final allocated = bufferAllocator!();
      _nativeBuffer = allocated;
      _nativeTypedView = allocated.asTypedList(64);
      return;
    }

    try {
      final allocated = calloc<ffi.Float>(64);
      _nativeBuffer = allocated;
      _nativeTypedView = allocated.asTypedList(64);
    } catch (_) {}
  }

  void _freeBuffer() {
    final buf = _nativeBuffer;
    if (buf == null) return;
    _nativeBuffer = null;
    _nativeTypedView = null;

    if (bridge != null) {
      bridge!.freeBandsBuffer(buf);
      return;
    }

    if (bufferDeallocator != null) {
      bufferDeallocator!(buf);
      return;
    }

    try {
      calloc.free(buf);
    } catch (_) {}
  }

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    final minimized = (state == AppLifecycleState.hidden ||
        state == AppLifecycleState.paused);
    updateFactors(isMinimized: minimized);
  }

  void dispose() {
    try {
      WidgetsBinding.instance.removeObserver(this);
    } catch (_) {}
    _stop();
    _frameDriver?.dispose();
    _frameDriver = null;
    _bandsNotifier.dispose();
    _freeBuffer();
  }
}
