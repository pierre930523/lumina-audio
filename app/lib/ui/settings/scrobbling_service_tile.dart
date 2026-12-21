import 'dart:async';

import 'package:material_ui/material_ui.dart';

import '../../models/scrobble_models.dart';
import '../../services/scrobble_controller.dart';
import '../theme/lumina_tokens.dart';
import 'settings_widgets.dart';

class ScrobblingServiceTile extends StatefulWidget {
  final ScrobbleServiceStatus status;
  final ScrobbleController controller;

  const ScrobblingServiceTile({
    super.key,
    required this.status,
    required this.controller,
  });

  @override
  State<ScrobblingServiceTile> createState() => _ScrobblingServiceTileState();
}

class _ScrobblingServiceTileState extends State<ScrobblingServiceTile> {
  bool _expanded = false;
  bool _saving = false;
  bool _obscureSecret = true;

  late final TextEditingController _baseUrlCtrl;
  late final TextEditingController _usernameCtrl;
  late final TextEditingController _apiKeyCtrl;
  late final TextEditingController _apiSecretCtrl;
  late final TextEditingController _sessionKeyCtrl;
  late final TextEditingController _passwordCtrl;
  late final TextEditingController _tokenCtrl;

  @override
  void initState() {
    super.initState();
    final st = widget.status;
    _baseUrlCtrl = TextEditingController(
      text: st.baseUrl ?? st.service.defaultBaseUrl,
    );
    _usernameCtrl = TextEditingController(text: st.username ?? '');
    _apiKeyCtrl = TextEditingController();
    _apiSecretCtrl = TextEditingController();
    _sessionKeyCtrl = TextEditingController();
    _passwordCtrl = TextEditingController();
    _tokenCtrl = TextEditingController();
  }

  @override
  void didUpdateWidget(covariant ScrobblingServiceTile oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.status.baseUrl != widget.status.baseUrl &&
        widget.status.baseUrl != null &&
        widget.status.baseUrl!.isNotEmpty) {
      _baseUrlCtrl.text = widget.status.baseUrl!;
    }
    if (oldWidget.status.username != widget.status.username &&
        widget.status.username != null &&
        widget.status.username!.isNotEmpty) {
      _usernameCtrl.text = widget.status.username!;
    }
  }

  @override
  void dispose() {
    _baseUrlCtrl.dispose();
    _usernameCtrl.dispose();
    _apiKeyCtrl.dispose();
    _apiSecretCtrl.dispose();
    _sessionKeyCtrl.dispose();
    _passwordCtrl.dispose();
    _tokenCtrl.dispose();
    super.dispose();
  }

  String _subtitleText(ScrobbleServiceStatus st) {
    final parts = <String>[];
    if (st.configured) {
      final user = (st.username != null && st.username!.isNotEmpty)
          ? '（${st.username}）'
          : '';
      parts.add('已綁定$user');
    } else {
      parts.add('尚未設定憑證');
    }
    if (st.pendingCount > 0) {
      parts.add('待補送 ${st.pendingCount} 筆');
    }
    return parts.join(' · ');
  }

  Future<void> _saveCredentials() async {
    if (_saving) return;
    setState(() => _saving = true);
    final kind = widget.status.service;
    final ScrobbleServiceConfigurePayload req;
    if (kind.usesAudioScrobblerAuth) {
      req = ScrobbleServiceConfigurePayload(
        service: kind,
        enabled: true,
        baseUrl: _baseUrlCtrl.text.trim(),
        username: _usernameCtrl.text.trim(),
        apiKey: _apiKeyCtrl.text.trim().isNotEmpty ? _apiKeyCtrl.text.trim() : null,
        apiSecret:
            _apiSecretCtrl.text.trim().isNotEmpty ? _apiSecretCtrl.text.trim() : null,
        sessionKey:
            _sessionKeyCtrl.text.trim().isNotEmpty ? _sessionKeyCtrl.text.trim() : null,
        password: _passwordCtrl.text.isNotEmpty ? _passwordCtrl.text : null,
      );
    } else if (kind == ScrobbleServiceKind.listenbrainz) {
      req = ScrobbleServiceConfigurePayload(
        service: kind,
        enabled: true,
        baseUrl: _baseUrlCtrl.text.trim(),
        token: _tokenCtrl.text.trim().isNotEmpty ? _tokenCtrl.text.trim() : null,
      );
    } else {
      req = ScrobbleServiceConfigurePayload(
        service: kind,
        enabled: true,
        baseUrl: _baseUrlCtrl.text.trim(),
        apiKey: _tokenCtrl.text.trim().isNotEmpty ? _tokenCtrl.text.trim() : null,
      );
    }
    final res = await widget.controller.configureService(req);
    if (!mounted) return;
    setState(() {
      _saving = false;
      if (res.ok) {
        _passwordCtrl.clear();
        _expanded = false;
      }
    });
  }

  Future<void> _clearCredentials() async {
    if (_saving) return;
    setState(() => _saving = true);
    await widget.controller.configureService(
      ScrobbleServiceConfigurePayload(
        service: widget.status.service,
        clearCredentials: true,
      ),
    );
    if (!mounted) return;
    _apiKeyCtrl.clear();
    _apiSecretCtrl.clear();
    _sessionKeyCtrl.clear();
    _passwordCtrl.clear();
    _tokenCtrl.clear();
    setState(() => _saving = false);
  }

  @override
  Widget build(BuildContext context) {
    final st = widget.status;
    final kind = st.service;
    return Padding(
      padding: const EdgeInsets.symmetric(
        horizontal: LuminaTokens.spaceMd + LuminaTokens.space2xs,
        vertical: LuminaTokens.spaceXs,
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Row(
            children: [
              Expanded(
                child: InkWell(
                  key: Key('btn_scrobble_expand_${kind.id}'),
                  borderRadius: BorderRadius.circular(LuminaTokens.radiusSm),
                  onTap: () => setState(() => _expanded = !_expanded),
                  child: Padding(
                    padding: const EdgeInsets.symmetric(vertical: 4),
                    child: Column(
                      crossAxisAlignment: CrossAxisAlignment.start,
                      children: [
                        Row(
                          children: [
                            Text(
                              kind.label,
                              style: const TextStyle(
                                color: LuminaTokens.textPrimary,
                                fontSize: 13.5,
                                fontWeight: FontWeight.w600,
                              ),
                            ),
                            const SizedBox(width: 6),
                            Icon(
                              _expanded
                                  ? Icons.expand_less_rounded
                                  : Icons.expand_more_rounded,
                              size: 17,
                              color: LuminaTokens.textMuted,
                            ),
                          ],
                        ),
                        const SizedBox(height: 2),
                        Text(
                          _subtitleText(st),
                          style: const TextStyle(
                            color: LuminaTokens.textMuted,
                            fontSize: 12,
                          ),
                        ),
                        if (st.lastError != null && st.lastError!.isNotEmpty) ...[
                          const SizedBox(height: 2),
                          Text(
                            st.lastError!,
                            maxLines: 2,
                            overflow: TextOverflow.ellipsis,
                            style: const TextStyle(
                              color: LuminaTokens.statusWarning,
                              fontSize: 11.5,
                            ),
                          ),
                        ],
                      ],
                    ),
                  ),
                ),
              ),
              const SizedBox(width: LuminaTokens.spaceSm),
              Switch(
                key: Key('switch_scrobble_${kind.id}'),
                value: st.enabled,
                onChanged: (val) {
                  unawaited(
                    widget.controller.configureService(
                      ScrobbleServiceConfigurePayload(
                        service: kind,
                        enabled: val,
                      ),
                    ),
                  );
                },
              ),
            ],
          ),
          if (_expanded) ...[
            const SizedBox(height: LuminaTokens.spaceXs),
            Container(
              padding: const EdgeInsets.all(LuminaTokens.spaceSm),
              decoration: BoxDecoration(
                color: LuminaTokens.glassPillBg,
                borderRadius: BorderRadius.circular(LuminaTokens.radiusSm),
                border: Border.all(color: LuminaTokens.glassCardBorder),
              ),
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: [
                  _field(
                    key: Key('input_scrobble_url_${kind.id}'),
                    controller: _baseUrlCtrl,
                    hint: kind == ScrobbleServiceKind.maloja
                        ? 'Maloja URL（例：https://maloja.example.com）'
                        : 'API Base URL（${kind.defaultBaseUrl}）',
                  ),
                  if (kind.usesAudioScrobblerAuth) ...[
                    const SizedBox(height: 6),
                    _field(
                      key: Key('input_scrobble_api_key_${kind.id}'),
                      controller: _apiKeyCtrl,
                      hint: 'API Key',
                      obscure: _obscureSecret,
                    ),
                    const SizedBox(height: 6),
                    _field(
                      key: Key('input_scrobble_api_secret_${kind.id}'),
                      controller: _apiSecretCtrl,
                      hint: 'API Secret',
                      obscure: _obscureSecret,
                    ),
                    const SizedBox(height: 6),
                    _field(
                      key: Key('input_scrobble_username_${kind.id}'),
                      controller: _usernameCtrl,
                      hint: '帳號名稱（Username）',
                    ),
                    const SizedBox(height: 6),
                    _field(
                      key: Key('input_scrobble_password_${kind.id}'),
                      controller: _passwordCtrl,
                      hint: '密碼（僅用於換取 Session Key，不會明文儲存）',
                      obscure: _obscureSecret,
                    ),
                    const SizedBox(height: 6),
                    _field(
                      key: Key('input_scrobble_session_${kind.id}'),
                      controller: _sessionKeyCtrl,
                      hint: '或直接貼上 Session Key（sk）',
                      obscure: _obscureSecret,
                    ),
                  ] else ...[
                    const SizedBox(height: 6),
                    _field(
                      key: Key('input_scrobble_token_${kind.id}'),
                      controller: _tokenCtrl,
                      hint: kind == ScrobbleServiceKind.listenbrainz
                          ? 'ListenBrainz User Token'
                          : 'Maloja API Key',
                      obscure: _obscureSecret,
                    ),
                  ],
                  const SizedBox(height: LuminaTokens.spaceSm),
                  Row(
                    children: [
                      IconButton(
                        tooltip: _obscureSecret ? '顯示金鑰' : '隱藏金鑰',
                        icon: Icon(
                          _obscureSecret
                              ? Icons.visibility_outlined
                              : Icons.visibility_off_outlined,
                          size: 17,
                          color: LuminaTokens.glassTextSecondary,
                        ),
                        onPressed: () =>
                            setState(() => _obscureSecret = !_obscureSecret),
                      ),
                      const Spacer(),
                      if (st.configured) ...[
                        OutlinedButton(
                          key: Key('btn_scrobble_clear_${kind.id}'),
                          style: LuminaSettingsStyles.outlinedButtonStyle(),
                          onPressed: _saving ? null : _clearCredentials,
                          child: const Text('清除憑證', style: TextStyle(fontSize: 12)),
                        ),
                        const SizedBox(width: LuminaTokens.spaceXs),
                      ],
                      ElevatedButton(
                        key: Key('btn_scrobble_save_${kind.id}'),
                        style: LuminaSettingsStyles.filledButtonStyle(),
                        onPressed: _saving ? null : _saveCredentials,
                        child: Text(
                          _saving ? '驗證中...' : '儲存並啟用',
                          style: const TextStyle(fontSize: 12),
                        ),
                      ),
                    ],
                  ),
                ],
              ),
            ),
          ],
        ],
      ),
    );
  }

  Widget _field({
    required Key key,
    required TextEditingController controller,
    required String hint,
    bool obscure = false,
  }) {
    return TextField(
      key: key,
      controller: controller,
      obscureText: obscure,
      style: const TextStyle(color: LuminaTokens.textPrimary, fontSize: 12.5),
      decoration: LuminaSettingsStyles.inputDecoration(hintText: hint),
    );
  }
}
