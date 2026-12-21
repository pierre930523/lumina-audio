import 'dart:async';

import 'package:material_ui/material_ui.dart';

import '../../models/scrobble_models.dart';
import '../../services/scrobble_controller.dart';
import '../theme/lumina_tokens.dart';
import 'scrobbling_service_tile.dart';
import 'settings_widgets.dart';

class ScrobblingSettingsCard extends StatefulWidget {
  final ScrobbleController controller;

  const ScrobblingSettingsCard({
    super.key,
    required this.controller,
  });

  @override
  State<ScrobblingSettingsCard> createState() => _ScrobblingSettingsCardState();
}

class _ScrobblingSettingsCardState extends State<ScrobblingSettingsCard> {
  double? _draggingThreshold;

  @override
  Widget build(BuildContext context) {
    return ListenableBuilder(
      listenable: widget.controller,
      builder: (context, _) {
        final status = widget.controller.status;
        final services = status.services.isNotEmpty
            ? status.services
            : ScrobbleServiceStatusSnapshotFallback.defaultServices;
        final effectiveThreshold =
            _draggingThreshold?.round() ?? status.thresholdPercent;

        return SettingsGroupCard(
          title: '播放紀錄同步與離線補發（Scrobbling）',
          description:
              '串連 Last.fm、Libre.fm、ListenBrainz 與自架 Maloja。所有金鑰與權杖均安全儲存於系統 Keyring，斷網時會自動寫入本機 SQLite 離線佇列並於連線恢復時補送。',
          children: [
            Padding(
              padding: const EdgeInsets.symmetric(
                horizontal: LuminaTokens.spaceMd + LuminaTokens.space2xs,
                vertical: LuminaTokens.spaceSm,
              ),
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: [
                  Row(
                    children: [
                      const Expanded(
                        child: Column(
                          crossAxisAlignment: CrossAxisAlignment.start,
                          children: [
                            Text(
                              'Scrobble 觸發門檻比例',
                              style: TextStyle(
                                color: LuminaTokens.textPrimary,
                                fontSize: 13.5,
                                fontWeight: FontWeight.w600,
                              ),
                            ),
                            SizedBox(height: 2),
                            Text(
                              '曲長需滿 30 秒；播滿設定比例或累計播放達 240 秒即送出紀錄（50%–100%）。',
                              style: TextStyle(
                                color: LuminaTokens.textMuted,
                                fontSize: 12,
                              ),
                            ),
                          ],
                        ),
                      ),
                      const SizedBox(width: LuminaTokens.spaceSm),
                      Container(
                        padding: const EdgeInsets.symmetric(
                          horizontal: 10,
                          vertical: 4,
                        ),
                        decoration: BoxDecoration(
                          color: LuminaTokens.glassPillBg,
                          borderRadius: BorderRadius.circular(
                            LuminaTokens.radiusSm,
                          ),
                          border: Border.all(
                            color: LuminaTokens.glassCardBorder,
                          ),
                        ),
                        child: Text(
                          '$effectiveThreshold%',
                          key: const Key('text_scrobble_threshold_value'),
                          style: const TextStyle(
                            color: LuminaTokens.textPrimary,
                            fontSize: 12.5,
                            fontWeight: FontWeight.w700,
                          ),
                        ),
                      ),
                    ],
                  ),
                  Slider(
                    key: const Key('slider_scrobble_threshold'),
                    min: 50,
                    max: 100,
                    divisions: 10,
                    value: effectiveThreshold.clamp(50, 100).toDouble(),
                    onChanged: (v) {
                      setState(() => _draggingThreshold = v);
                    },
                    onChangeEnd: (v) {
                      final rounded = (v / 5).round() * 5;
                      setState(() => _draggingThreshold = null);
                      unawaited(widget.controller.setThresholdPercent(rounded));
                    },
                  ),
                ],
              ),
            ),
            const Divider(color: LuminaTokens.glassCardDivider, height: 1),
            Padding(
              padding: const EdgeInsets.symmetric(
                horizontal: LuminaTokens.spaceMd + LuminaTokens.space2xs,
                vertical: LuminaTokens.spaceSm,
              ),
              child: Row(
                children: [
                  Expanded(
                    child: Column(
                      crossAxisAlignment: CrossAxisAlignment.start,
                      children: [
                        Text(
                          '離線佇列待補送：${status.totalPending} 筆',
                          key: const Key('text_scrobble_pending_count'),
                          style: const TextStyle(
                            color: LuminaTokens.textPrimary,
                            fontSize: 13,
                            fontWeight: FontWeight.w600,
                          ),
                        ),
                        if (widget.controller.lastActionNotice != null) ...[
                          const SizedBox(height: 2),
                          Text(
                            widget.controller.lastActionNotice!,
                            key: const Key('text_scrobble_action_notice'),
                            style: TextStyle(
                              color: widget.controller.lastActionIsError
                                  ? LuminaTokens.statusWarning
                                  : LuminaTokens.statusSuccess,
                              fontSize: 11.5,
                            ),
                          ),
                        ],
                      ],
                    ),
                  ),
                  const SizedBox(width: LuminaTokens.spaceSm),
                  OutlinedButton(
                    key: const Key('btn_scrobble_flush_now'),
                    style: LuminaSettingsStyles.outlinedButtonStyle(),
                    onPressed: widget.controller.isFlushing
                        ? null
                        : () => unawaited(widget.controller.flushBacklog()),
                    child: Text(
                      widget.controller.isFlushing ? '補送中...' : '立即補送',
                      style: const TextStyle(fontSize: 12),
                    ),
                  ),
                ],
              ),
            ),
            for (final svc in services) ...[
              const Divider(color: LuminaTokens.glassCardDivider, height: 1),
              ScrobblingServiceTile(
                key: Key('tile_scrobble_${svc.service.id}'),
                status: svc,
                controller: widget.controller,
              ),
            ],
          ],
        );
      },
    );
  }
}

abstract final class ScrobbleServiceStatusSnapshotFallback {
  static List<ScrobbleServiceStatus> get defaultServices => ScrobbleServiceKind
      .values
      .map((s) => ScrobbleServiceStatus(service: s))
      .toList(growable: false);
}
