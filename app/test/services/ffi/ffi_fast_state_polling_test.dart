import 'package:flutter_test/flutter_test.dart';
import 'package:lumina_app/models/playback_state.dart';
import 'package:lumina_app/services/ffi_audio_service.dart';

void main() {
  group('FfiAudioService zero-JSON fast playback state polling', () {
    test('steady-state ticks skip full JSON fetch and update position/seek', () {
      final ffi = FfiAudioService(headless: true);
      addTearDown(ffi.dispose);

      // Seed active playing state at epoch=1, swapGen=1, track present.
      ffi.setActiveEpochForTest(1);
      final accepted = ffi.processStateJsonForTest(const <String, dynamic>{
        'state_code': 2,
        'position_ms': 1000,
        'duration_ms': 180000,
        'playback_epoch': 1,
        'seek_epoch': 1,
        'swap_generation': 1,
        'play_request_id': 1,
        'loaded_request_id': 1,
        'current_track_id': 'trk-fast',
        'current_track': <String, dynamic>{
          'track_id': 'trk-fast',
          'title': 'Fast Track',
          'artist': 'Artist',
          'duration_ms': 180000,
        },
      });
      expect(accepted, isTrue);

      var jsonFetchCount = 0;
      bool fetchJson() {
        jsonFetchCount++;
        return true;
      }

      // Steady-state playing ticks advance position without JSON fetch.
      expect(
        ffi.processFastStateForTest(
          stateCode: 2,
          posMs: 1100,
          durMs: 180000,
          playbackEpoch: 1,
          seekEpoch: 1,
          swapGen: 1,
          playReqId: 1,
          loadedReqId: 1,
          fullJsonFetcher: fetchJson,
        ),
        isTrue,
      );
      expect(
        ffi.processFastStateForTest(
          stateCode: 2,
          posMs: 1200,
          durMs: 180000,
          playbackEpoch: 1,
          seekEpoch: 2,
          swapGen: 1,
          playReqId: 1,
          loadedReqId: 1,
          isSeeking: true,
          deviceLost: true,
          fullJsonFetcher: fetchJson,
        ),
        isTrue,
      );
      expect(jsonFetchCount, 0);
      expect(ffi.currentState.position, const Duration(milliseconds: 1200));
      expect(ffi.currentState.seekEpoch, 2);
      expect(ffi.currentState.isSeeking, isTrue);
      expect(ffi.currentState.deviceLost, isTrue);
    });

    test('triggers full JSON fetch on epoch, swap, status, error, or standby changes', () {
      final ffi = FfiAudioService(headless: true);
      addTearDown(ffi.dispose);

      ffi.setActiveEpochForTest(2);
      ffi.processStateJsonForTest(const <String, dynamic>{
        'state_code': 2,
        'position_ms': 500,
        'duration_ms': 120000,
        'playback_epoch': 2,
        'seek_epoch': 0,
        'swap_generation': 3,
        'play_request_id': 2,
        'loaded_request_id': 2,
        'current_track_id': 'trk-a',
        'current_track': <String, dynamic>{
          'track_id': 'trk-a',
          'title': 'Track A',
          'duration_ms': 120000,
        },
      });

      var jsonFetchCount = 0;
      bool fetchJson() {
        jsonFetchCount++;
        return true;
      }

      // 1. playbackEpoch change
      ffi.processFastStateForTest(
        stateCode: 2,
        posMs: 600,
        durMs: 120000,
        playbackEpoch: 3,
        seekEpoch: 0,
        swapGen: 3,
        playReqId: 2,
        loadedReqId: 2,
        fullJsonFetcher: fetchJson,
      );
      expect(jsonFetchCount, 1);

      // 2. swapGeneration change
      ffi.processFastStateForTest(
        stateCode: 2,
        posMs: 600,
        durMs: 120000,
        playbackEpoch: 2,
        seekEpoch: 0,
        swapGen: 4,
        playReqId: 2,
        loadedReqId: 2,
        fullJsonFetcher: fetchJson,
      );
      expect(jsonFetchCount, 2);

      // 3. status transition (Playing -> Paused)
      ffi.processFastStateForTest(
        stateCode: 3,
        posMs: 600,
        durMs: 120000,
        playbackEpoch: 2,
        seekEpoch: 0,
        swapGen: 3,
        playReqId: 2,
        loadedReqId: 2,
        fullJsonFetcher: fetchJson,
      );
      expect(jsonFetchCount, 3);

      // 4. hasError flag
      ffi.processFastStateForTest(
        stateCode: 2,
        posMs: 600,
        durMs: 120000,
        playbackEpoch: 2,
        seekEpoch: 0,
        swapGen: 3,
        playReqId: 2,
        loadedReqId: 2,
        hasError: true,
        fullJsonFetcher: fetchJson,
      );
      expect(jsonFetchCount, 4);

      // 5. standbyReady transition
      ffi.processFastStateForTest(
        stateCode: 2,
        posMs: 600,
        durMs: 120000,
        playbackEpoch: 2,
        seekEpoch: 0,
        swapGen: 3,
        playReqId: 2,
        loadedReqId: 2,
        standbyReady: true,
        fullJsonFetcher: fetchJson,
      );
      expect(jsonFetchCount, 5);

      // Stale epoch is ignored without fetching JSON.
      final stale = ffi.processFastStateForTest(
        stateCode: 2,
        posMs: 100,
        durMs: 120000,
        playbackEpoch: 1,
        seekEpoch: 0,
        swapGen: 3,
        playReqId: 2,
        loadedReqId: 2,
        fullJsonFetcher: fetchJson,
      );
      expect(stale, isFalse);
      expect(jsonFetchCount, 5);
      expect(ffi.currentState.status, PlaybackStatus.playing);
    });
  });
}
