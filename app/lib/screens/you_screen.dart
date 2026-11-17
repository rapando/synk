import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart';
import 'package:qr_flutter/qr_flutter.dart';

import '../components/components.dart';
import '../engine/error_text.dart';
import '../engine/models.dart';
import '../engine/providers.dart';
import '../l10n/app_localizations.dart';
import '../platform/code_scanner.dart';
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
import 'scan_screen.dart';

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
            SynkScreenTitle(title: l10n.tabYou),
            Expanded(
              child: ListView(
                padding: const EdgeInsets.fromLTRB(
                  SynkSpace.gutter,
                  SynkSpace.s4,
                  SynkSpace.gutter,
                  SynkSpace.gutter,
                ),
                children: [
                  SynkGroup(
                    rows: [
                      _ProfileRow(
                        username: username,
                        subtitle: deviceName.isEmpty
                            ? l10n.thisDevice
                            : l10n.thisDeviceNamed(deviceName),
                        onShowCode: () => showSynkSheet<void>(
                          context,
                          (_) => InviteCodeSheet(username: username),
                        ),
                      ),
                    ],
                  ),
                  const SizedBox(height: SynkSpace.s24),
                  SynkGroup(
                    header: l10n.myDevices,
                    dividerInset:
                        SynkSpace.s16 + SynkSizes.icon + SynkSpace.s12,
                    rows: [
                      for (final d in devices)
                        SynkGroupRow(
                          leading: const SynkIcon(
                            SynkGlyph.phone,
                            color: SynkColors.textMuted,
                          ),
                          title: '@${d.username}',
                          titleMono: true,
                          subtitle: d.online
                              ? l10n.statusOnline
                              : l10n.statusOffline,
                          subtitlePresence: StatusDot(
                            d.online ? Presence.online : Presence.offline,
                          ),
                        ),
                      SynkGroupRow(
                        leading: const SynkIcon(
                          SynkGlyph.plus,
                          color: SynkColors.cyan,
                        ),
                        title: l10n.saveDevice,
                        titleTone: SynkTone.motion,
                        onTap: () => openAddPerson(context, ref),
                      ),
                      if (ref.watch(scanSupportedProvider))
                        SynkGroupRow(
                          leading: const SynkIcon(
                            SynkGlyph.qr,
                            color: SynkColors.textMuted,
                          ),
                          title: l10n.scanCode,
                          onTap: () => Navigator.of(context).push(
                            MaterialPageRoute<void>(
                              builder: (_) => const ScanScreen(),
                            ),
                          ),
                        ),
                    ],
                  ),
                  const SizedBox(height: SynkSpace.s24),
                  SynkGroup(
                    header: l10n.transfersSection,
                    rows: [
                      if (ref.watch(mobileDataSettingProvider))
                        SynkGroupRow(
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
                      SynkGroupRow(
                        title: l10n.compress,
                        trailing: SynkToggle(
                          value: settings.compress,
                          semanticLabel: l10n.compress,
                          onChanged: notifier.setCompress,
                        ),
                      ),
                      SynkGroupRow(
                        title: l10n.saveFilesTo,
                        subtitle: saveLabel,
                        chevron: macOS,
                        onTap: macOS
                            ? () => ref
                                  .read(chosenSaveFolderProvider.notifier)
                                  .choose()
                            : null,
                      ),
                    ],
                  ),
                  const SizedBox(height: SynkSpace.s24),
                  SynkGroup(
                    rows: [
                      SynkGroupRow(
                        title: l10n.resetDevice,
                        titleTone: SynkTone.failed,
                        centred: true,
                        onTap: () => confirmResetDevice(context, ref),
                      ),
                    ],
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

/// The profile block: avatar, @username, this device's name, and Show code
/// (the QR code).
class _ProfileRow extends StatelessWidget {
  const _ProfileRow({
    required this.username,
    required this.subtitle,
    required this.onShowCode,
  });

  final String username;
  final String subtitle;
  final VoidCallback onShowCode;

  @override
  Widget build(BuildContext context) {
    final l10n = AppLocalizations.of(context);
    return Padding(
      padding: const EdgeInsets.all(SynkSpace.s16),
      child: Row(
        children: [
          SynkAvatar(name: username, size: SynkAvatarSize.large),
          const SizedBox(width: SynkSpace.s16),
          Expanded(
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              mainAxisSize: MainAxisSize.min,
              children: [
                Text(
                  '@$username',
                  style: SynkText.monoLarge.copyWith(
                    fontSize: 17,
                    fontWeight: FontWeight.w500,
                  ),
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                ),
                Text(
                  subtitle,
                  style: SynkText.caption,
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                ),
              ],
            ),
          ),
          SynkTappable(
            onTap: onShowCode,
            alignment: AlignmentDirectional.centerEnd,
            child: Row(
              mainAxisSize: MainAxisSize.min,
              children: [
                const SynkIcon(SynkGlyph.qr, color: SynkColors.cyan),
                const SizedBox(width: SynkSpace.s6),
                Text(
                  l10n.showCode,
                  style: SynkText.action.copyWith(color: SynkColors.cyan),
                ),
              ],
            ),
          ),
        ],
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
/// When someone connects through it while it is open, it asks whether that
/// is the person's own device (never assumed from the scan alone).
class InviteCodeSheet extends ConsumerStatefulWidget {
  const InviteCodeSheet({super.key, required this.username});

  final String username;

  @override
  ConsumerState<InviteCodeSheet> createState() => _InviteCodeSheetState();
}

class _InviteCodeSheetState extends ConsumerState<InviteCodeSheet> {
  /// Who was already connected when the sheet opened.
  final Set<String> _known = {};

  /// Someone who connected while this was open, not yet answered.
  String? _asking;

  @override
  void initState() {
    super.initState();
    _known.addAll(ref.read(contactsProvider).contacts.map((c) => c.username));
  }

  Future<void> _mine(String name) async {
    try {
      await ref.read(contactsRepositoryProvider).setMyDevice(name, mine: true);
    } on EngineError catch (e) {
      if (mounted) showSynkToast(context, errorSentence(e.message));
    }
    if (mounted) Navigator.of(context).pop();
  }

  @override
  Widget build(BuildContext context) {
    final l10n = AppLocalizations.of(context);
    ref.listen(contactsProvider, (_, next) {
      if (_asking != null) return;
      for (final c in next.contacts) {
        if (_known.add(c.username) && !c.isMine) {
          setState(() => _asking = c.username);
          return;
        }
      }
    });
    if (_asking case final name?) {
      return SynkSheet(
        children: [
          Semantics(
            liveRegion: true,
            child: Text(
              l10n.isYourDeviceTitle(name),
              textAlign: TextAlign.center,
              style: SynkText.titleSmall,
            ),
          ),
          Text(
            l10n.isYourDeviceBody,
            textAlign: TextAlign.center,
            style: SynkText.caption,
          ),
          PrimaryButton(label: l10n.yesMyDevice, onPressed: () => _mine(name)),
          SynkTappable(
            onTap: () => Navigator.of(context).pop(),
            child: Text(
              l10n.noNotMine,
              style: SynkText.body.copyWith(color: SynkColors.textMuted),
            ),
          ),
        ],
      );
    }
    final username = widget.username;
    final invite = ref.watch(codeInviteProvider);
    final now = ref.watch(clockProvider)();
    final scanHere = ref.watch(scanSupportedProvider);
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
          if (!scanHere)
            Text(
              l10n.scanFromPhone,
              textAlign: TextAlign.center,
              style: SynkText.body,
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
