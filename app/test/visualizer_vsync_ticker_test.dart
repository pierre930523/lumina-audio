import 'dart:ffi' as ffi;
import 'dart:typed_data';

import 'package:flutter_test/flutter_test.dart';
import 'package:lumina_app/services/visualizer_lifecycle_coordinator.dart';

class _MockVisualizerBridge implements VisualizerEngineBridge {
  final Float32List mockBandsData = Float32List(64);
  int setEnabledCalls = 0;
  int lastEnabled = -1;

  @override
  int setVisualizerEnabled(int enabled) {
    setEnabledCalls++;
    lastEnabled = enabled;
    return 0;
  }

  @override
  int isVisualizerEnabled() => lastEnabled == 1 ? 1 : 0;

  @override
  int getVisualizerBands(ffi.Pointer<ffi.Float> outPtr, int maxCount) {
    if (outPtr.address == 0 || maxCount < 64) return 0;
    outPtr.asTypedList(64).setAll(0, mockBandsData);
    return 64;
  }

  @override
  ffi.Pointer<ffi.Float>? allocateBandsBuffer() => null;

  @override
  void freeBandsBuffer(ffi.Pointer<ffi.Float> ptr) {}
}

void main() {
  testWidgets(
    'VSync Ticker drives active coordinator and stops cleanly on deactivate',
    (tester) async {
      final bridge = _MockVisualizerBridge();
      final coordinator = VisualizerLifecycleCoordinator(
        bridge: bridge,
        enablePollingTimer: true,
      );
      addTearDown(coordinator.dispose);

      bridge.mockBandsData[7] = 0.6;
      coordinator.updateFactors(
        enabled: true,
        isPlaying: true,
        isVisible: true,
        isMinimized: false,
      );
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 16));
      await tester.pump(const Duration(milliseconds: 16));
      expect(coordinator.tickerCount, greaterThanOrEqualTo(1));
      expect(coordinator.bandsNotifier.value[7], closeTo(0.6, 0.001));

      final ticksAtDeactivate = coordinator.tickerCount;
      coordinator.updateFactors(isVisible: false);
      await tester.pump(const Duration(milliseconds: 32));
      expect(coordinator.tickerCount, ticksAtDeactivate);
      expect(bridge.lastEnabled, 0);
    },
  );
}
