import 'package:material_ui/material_ui.dart';

import '../../models/studio_models.dart';
import '../theme/lumina_tokens.dart';
import 'settings_widgets.dart';

class LoudnessNormalizationCard extends StatelessWidget {
  final bool strictLocked;
  final ReplayGainModeOption currentMode;
  final ValueChanged<ReplayGainModeOption> onSelectMode;

  const LoudnessNormalizationCard({
    super.key,
    required this.strictLocked,
    required this.currentMode,
    required this.onSelectMode,
  });

  @override
  Widget build(BuildContext context) {
    final primaryColor = strictLocked
        ? LuminaTokens.textDisabled
        : LuminaTokens.textPrimary;
    final secondaryColor = strictLocked
        ? LuminaTokens.textDisabled
        : LuminaTokens.textSecondary;

    return SettingsGroupCard(
      title: '響度標準化（-14 LUFS）',
      children: [
        Padding(
          key: const Key('loudness_normalization_row'),
          padding: const EdgeInsets.symmetric(
            horizontal: LuminaTokens.spaceMd,
            vertical: LuminaTokens.spaceSm,
          ),
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              Row(
                crossAxisAlignment: CrossAxisAlignment.center,
                children: [
                  Expanded(
                    child: Column(
                      crossAxisAlignment: CrossAxisAlignment.start,
                      children: [
                        Text(
                          '跨平台響度標準化模式',
                          style: TextStyle(
                            color: primaryColor,
                            fontSize: 13.5,
                            fontWeight: FontWeight.w500,
                          ),
                        ),
                        const SizedBox(height: 2),
                        Text(
                          '統一 YouTube Music、Tidal、Deezer、Qobuz 與本地 ReplayGain 音量至 -14 LUFS 基準，並自動啟用峰值防削波保護。',
                          style: TextStyle(
                            color: secondaryColor,
                            fontSize: 12,
                            height: 1.35,
                          ),
                        ),
                      ],
                    ),
                  ),
                  if (strictLocked) ...[
                    const SizedBox(width: LuminaTokens.spaceSm),
                    Tooltip(
                      message:
                          '嚴格位元完美模式作用中，響度標準化與 DSP 已強制旁通以確保 100% 位元直出',
                      child: Container(
                        key: const Key('badge_loudness_strict_locked'),
                        padding: const EdgeInsets.symmetric(
                          horizontal: 8,
                          vertical: 4,
                        ),
                        decoration: BoxDecoration(
                          color: LuminaTokens.statusWarning.withValues(
                            alpha: 0.14,
                          ),
                          borderRadius: BorderRadius.circular(
                            LuminaTokens.radiusSm,
                          ),
                          border: Border.all(
                            color: LuminaTokens.statusWarning.withValues(
                              alpha: 0.55,
                            ),
                          ),
                        ),
                        child: const Row(
                          mainAxisSize: MainAxisSize.min,
                          children: [
                            Icon(
                              Icons.lock_outline_rounded,
                              size: 13,
                              color: LuminaTokens.statusWarning,
                            ),
                            SizedBox(width: 4),
                            Text(
                              '嚴格模式已鎖定',
                              style: TextStyle(
                                color: LuminaTokens.statusWarning,
                                fontSize: 11.5,
                                fontWeight: FontWeight.w600,
                              ),
                            ),
                          ],
                        ),
                      ),
                    ),
                  ],
                ],
              ),
              const SizedBox(height: LuminaTokens.spaceSm),
              Tooltip(
                message: strictLocked
                    ? '嚴格位元完美模式作用中，停用嚴格模式後方可調整響度標準化'
                    : '選擇 -14 LUFS 響度標準化模式（關閉／單曲增益／專輯增益）',
                child: DecoratedBox(
                  decoration: LuminaSettingsStyles.segmentedCapsuleDecoration(),
                  child: Padding(
                    padding: const EdgeInsets.all(3),
                    child: Wrap(
                      spacing: 4,
                      runSpacing: 4,
                      children: [
                        for (final mode in ReplayGainModeOption.values)
                          LuminaSettingsStyles.frostedSegmentChip(
                            key: Key('chip_loudness_mode_${mode.apiValue}'),
                            label: mode.label,
                            selected: currentMode == mode,
                            disabled: strictLocked,
                            onSelected: strictLocked
                                ? null
                                : (_) => onSelectMode(mode),
                          ),
                      ],
                    ),
                  ),
                ),
              ),
            ],
          ),
        ),
      ],
    );
  }
}
