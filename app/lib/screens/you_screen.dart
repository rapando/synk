import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart';
import 'package:qr_flutter/qr_flutter.dart';

import '../components/components.dart';
import '../engine/error_text.dart';
import '../engine/models.dart';
import '../engine/providers.dart';
import '../l10n/app_localizations.dart';
import '../platform/save_location.dart';
import '../state/clock.dart';
import '../state/invites.dart';
import '../state/platform_info.dart';
import '../state/settings.dart';
import '../theme/glyphs.dart';
import '../theme/tokens.dart';
import '../theme/tone.dart';
import '../theme/typography.dart';
import 'invite_actions.dart';
import 'navigation.dart';

/// You (mockup screen 6): this device and its code, saved devices, transfer
/// settings, and Reset this device.
class YouScreen extends ConsumerWidget {
  const YouScreen({super.key});

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final l10n = AppLocalizations.of(context);
    final username = ref.watch(identityProvider).username ?? '';
    final deviceName = ref.watch(deviceInfoProvider).value?.name ?? '';
    final devices = ref.watch(contactsProvider.select((c) => c.myDevices));
    final settings = ref.watch(settingsProvider).value ?? const SynkSettings();
    final notifier = ref.read(settingsProvider.notifier);
    final macOS = ref.watch(isMacOSProvider);
    // Android: fixed public folder. macOS: the engine's folder, or the one
    // just chosen (it applies from the next start). iOS: the app's Documents
    // folder, which the Files app shows under the app's name.
    final saveDir = macOS
        ? ref.watch(chosenSaveFolderProvider) ?? ref.watch(saveDirProvider)
        : androidSaveLocation;
    final saveLabel = ref.watch(isIOSProvider)
        ? l10n.appTitle
        : saveDir == null
        ? null
        : shortPath(saveDir);

    return ColoredBox(
      color: SynkColors.canvas,
      child: SafeArea(
        bottom: false,
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            SynkTopBar(title: l10n.tabYou),
            Expanded(
              child: ListView(
                padding: const EdgeInsets.fromLTRB(
                  SynkSpace.gutter,
                  SynkSpace.s4,
                  SynkSpace.gutter,
                  SynkSpace.gutter,
                ),
                children: [
                  SynkListRow(
                    leading: SynkAvatar(name: username),
                    title: '@$username',
                    titleMono: true,
                    subtitle: deviceName.isEmpty
                        ? l10n.thisDevice
                        : l10n.thisDeviceNamed(deviceName),
                    trailing: SynkRowAction(
                      label: l10n.showCode,
                      tone: SynkTone.motion,
                      onTap: () => showSynkSheet<void>(
                        context,
                        (_) => InviteCodeSheet(username: username),
                      ),
                    ),
                  ),
                  SectionLabel(l10n.myDevices),
                  for (final d in devices)
                    SynkListRow(
                      leading: const SynkIcon(
                        SynkGlyph.phone,
                        color: SynkColors.textMuted,
                      ),
                      title: '@${d.username}',
                      titleMono: true,
                      subtitle: d.online
                          ? l10n.statusOnline
                          : l10n.statusOffline,
                      subtitlePresence: d.online
                          ? Presence.online
                          : Presence.offline,
                    ),
                  SynkListRow(
                    leading: const SynkIcon(
                      SynkGlyph.plus,
                      color: SynkColors.cyan,
                    ),
                    title: l10n.saveDevice,
                    titleTone: SynkTone.motion,
                    onTap: () => openAddPerson(context, ref),
                  ),
                  SectionLabel(l10n.transfersSection),
                  if (ref.watch(mobileDataSettingProvider))
                    SynkListRow(
                      title: l10n.useMobileData,
                      subtitle: settings.useMobileData
                          ? null
                          : l10n.mobileDataOff,
                      trailing: SynkToggle(
                        value: settings.useMobileData,
                        semanticLabel: l10n.useMobileData,
                        onChanged: notifier.setUseMobileData,
                      ),
                    ),
                  SynkListRow(
                    title: l10n.compress,
                    trailing: SynkToggle(
                      value: settings.compress,
                      semanticLabel: l10n.compress,
                      onChanged: notifier.setCompress,
                    ),
                  ),
                  SynkListRow(
                    title: l10n.saveFilesTo,
                    subtitle: saveLabel,
                    onTap: macOS
                        ? () => ref
                              .read(chosenSaveFolderProvider.notifier)
                              .choose()
                        : null,
                  ),
                  const SizedBox(height: SynkSpace.s24),
                  SynkListRow(
                    title: l10n.resetDevice,
                    titleTone: SynkTone.failed,
                    onTap: () => confirmResetDevice(context, ref),
                  ),
                ],
              ),
            ),
          ],
        ),
      ),
    );
  }
}

/// "Reset this device?" with Reset and Cancel (You, and the Not approved and
/// Account disabled screens).
Future<void> confirmResetDevice(BuildContext context, WidgetRef ref) =>
    showSynkSheet<void>(context, (sheet) {
      final l10n = AppLocalizations.of(sheet);
      return SynkSheet(
        children: [
          Text(l10n.resetTitle, style: SynkText.titleSmall),
          Text(l10n.resetBody, style: SynkText.caption),
          PrimaryButton(
            label: l10n.reset,
            onPressed: () async {
              Navigator.of(sheet).pop();
              try {
                await ref.read(identityRepositoryProvider).reset();
              } on EngineError catch (e) {
                if (context.mounted) {
                  showSynkToast(context, errorSentence(e.message));
                }
              }
            },
          ),
          SynkTappable(
            onTap: () => Navigator.of(sheet).pop(),
            child: Text(
              l10n.cancel,
              style: SynkText.body.copyWith(color: SynkColors.textMuted),
            ),
          ),
        ],
      );
    });

/// The last two parts of a path: "Downloads / Synk".
String shortPath(String path) {
  final parts = path
      .split(RegExp(r'[/\\]'))
      .where((p) => p.isNotEmpty)
      .toList();
  if (parts.length <= 2) return parts.join(' / ');
  return parts.sublist(parts.length - 2).join(' / ');
}

/// "Show code": a QR code of a fresh invite link, the link, Copy and Share.
class InviteCodeSheet extends ConsumerWidget {
  const InviteCodeSheet({super.key, required this.username});

  final String username;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final l10n = AppLocalizations.of(context);
    final invite = ref.watch(codeInviteProvider);
    final now = ref.watch(clockProvider)();
    return SynkSheet(
      children: switch (invite) {
        AsyncData(:final value) => [
          Center(
            child: Container(
              padding: const EdgeInsets.all(SynkSpace.s12),
              decoration: BoxDecoration(
                color: SynkColors.textHigh,
                borderRadius: BorderRadius.circular(SynkRadii.field),
              ),
              child: QrImageView(
                data: value.shareLink,
                size: SynkSizes.qrCode,
                padding: EdgeInsets.zero,
                backgroundColor: SynkColors.textHigh,
                semanticsLabel: l10n.inviteCodeLabel(username),
                eyeStyle: const QrEyeStyle(
                  eyeShape: QrEyeShape.square,
                  color: SynkColors.canvas,
                ),
                dataModuleStyle: const QrDataModuleStyle(
                  dataModuleShape: QrDataModuleShape.square,
                  color: SynkColors.canvas,
                ),
              ),
            ),
          ),
          Text(
            value.shareLink,
            textAlign: TextAlign.center,
            style: SynkText.mono,
          ),
          Text(
            l10n.inviteNote(
              (value.expiresAt.difference(now).inHours / Duration.hoursPerDay)
                  .ceil()
                  .clamp(1, 99),
            ),
            textAlign: TextAlign.center,
            style: SynkText.caption,
          ),
          Row(
            children: [
              Expanded(
                child: SecondaryButton(
                  label: l10n.copy,
                  onPressed: () => copyInviteLink(context, value.shareLink),
                ),
              ),
              const SizedBox(width: SynkSpace.s12),
              Expanded(
                child: PrimaryButton(
                  label: l10n.share,
                  onPressed: () =>
                      shareInviteLink(context, ref, value.shareLink),
                ),
              ),
            ],
          ),
        ],
        AsyncError(:final error) => [
          Text(
            error is EngineError
                ? errorSentence(error.message)
                : error.runtimeType.toString(),
            textAlign: TextAlign.center,
            style: SynkText.body.copyWith(color: SynkTone.failed.color),
          ),
        ],
        _ => [const SizedBox(height: SynkSizes.qrCode)],
      },
    );
  }
}
