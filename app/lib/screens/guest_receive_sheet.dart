import 'dart:async';

import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart';
import 'package:qr_flutter/qr_flutter.dart';

import '../components/components.dart';
import '../engine/error_text.dart';
import '../engine/models.dart';
import '../engine/providers.dart';
import '../l10n/app_localizations.dart';
import '../lock/app_lock.dart';
import '../state/clock.dart';
import '../state/guest_receive.dart';
import '../theme/tokens.dart';
import '../theme/tone.dart';
import '../theme/typography.dart';
import 'navigation.dart';

/// Opens "Receive from anyone" and starts the link (SPEC §4 "Guest receive").
/// Closing the sheet does not stop the link; Stop does.
Future<void> showGuestReceiveSheet(BuildContext context, WidgetRef ref) {
  final guest = ref.read(guestReceiveProvider.notifier);
  if (ref.read(guestReceiveProvider).link == null) guest.start().ignore();
  return showSynkSheet<void>(context, (_) => const GuestReceiveSheet());
}

/// The receive sheet: the QR code and the link with Copy link (the one
/// primary action), the 15-minute countdown, Stop, and the trust line; or
/// "Connect to Wi-Fi to receive from anyone"; or the expired answer.
class GuestReceiveSheet extends ConsumerWidget {
  const GuestReceiveSheet({super.key});

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final l10n = AppLocalizations.of(context);
    final guest = ref.watch(guestReceiveProvider);
    final now = ref.watch(clockProvider)();
    final notifier = ref.read(guestReceiveProvider.notifier);
    final link = guest.link;

    final Widget declined = switch (guest.declined) {
      final d? => Text(
        l10n.guestDeclined(
          d.files.length,
          d.device.isEmpty ? l10n.guestUnknownDevice : d.device,
        ),
        textAlign: TextAlign.center,
        style: SynkText.caption,
      ),
      null => const SizedBox.shrink(),
    };

    if (guest.problem == GuestProblem.noNetwork) {
      return SynkSheet(
        children: [
          Semantics(
            liveRegion: true,
            child: Text(
              l10n.guestNoNetwork,
              textAlign: TextAlign.center,
              style: SynkText.titleSmall,
            ),
          ),
          SynkTappable(
            onTap: notifier.start,
            child: Text(
              l10n.tryAgain,
              style: SynkText.action.copyWith(color: SynkColors.cyan),
            ),
          ),
        ],
      );
    }
    if (guest.problem == GuestProblem.failed) {
      return SynkSheet(
        children: [
          Text(
            errorSentence(guest.problemText ?? ''),
            textAlign: TextAlign.center,
            style: SynkText.body.copyWith(color: SynkTone.failed.color),
          ),
          SynkTappable(
            onTap: notifier.start,
            child: Text(
              l10n.tryAgain,
              style: SynkText.action.copyWith(color: SynkColors.cyan),
            ),
          ),
        ],
      );
    }
    if (link == null && guest.ended || link != null && guest.expiredAt(now)) {
      return SynkSheet(
        children: [
          Semantics(
            liveRegion: true,
            child: Text(
              l10n.guestExpiredTitle,
              textAlign: TextAlign.center,
              style: SynkText.titleSmall,
            ),
          ),
          Text(
            l10n.guestExpiredBody,
            textAlign: TextAlign.center,
            style: SynkText.caption,
          ),
          declined,
          PrimaryButton(
            label: l10n.guestNewLink,
            onPressed: () async {
              if (link != null) await notifier.stop();
              await notifier.start();
            },
          ),
        ],
      );
    }
    if (link == null) {
      return const SynkSheet(children: [SizedBox(height: SynkSizes.qrCode)]);
    }

    final endsAt = guest.endsAt;
    return SynkSheet(
      children: [
        Center(
          child: Container(
            padding: const EdgeInsets.all(SynkSpace.s12),
            decoration: BoxDecoration(
              color: SynkColors.textHigh,
              borderRadius: BorderRadius.circular(SynkRadii.field),
            ),
            child: QrImageView(
              data: link.link,
              size: SynkSizes.qrCode,
              padding: EdgeInsets.zero,
              backgroundColor: SynkColors.textHigh,
              semanticsLabel: l10n.guestQrLabel,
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
        Text(link.link, textAlign: TextAlign.center, style: SynkText.monoSmall),
        if (endsAt != null) GuestCountdown(endsAt: endsAt),
        Text(
          l10n.guestTrust,
          textAlign: TextAlign.center,
          style: SynkText.caption,
        ),
        declined,
        PrimaryButton(
          label: l10n.guestCopyLink,
          onPressed: () => _copy(context, link.link),
        ),
        SynkTappable(
          onTap: () {
            notifier.stop().ignore();
            Navigator.of(context).maybePop();
          },
          child: Text(
            l10n.guestStop,
            style: SynkText.action.copyWith(color: SynkColors.textMuted),
          ),
        ),
      ],
    );
  }

  Future<void> _copy(BuildContext context, String link) async {
    await Clipboard.setData(ClipboardData(text: link));
    if (context.mounted) {
      showSynkToast(context, AppLocalizations.of(context).linkCopied);
    }
  }
}

/// "14:32 left", counting down each second until [endsAt].
class GuestCountdown extends ConsumerStatefulWidget {
  const GuestCountdown({super.key, required this.endsAt});

  final DateTime endsAt;

  @override
  ConsumerState<GuestCountdown> createState() => _GuestCountdownState();
}

class _GuestCountdownState extends ConsumerState<GuestCountdown> {
  Timer? _tick;

  @override
  void initState() {
    super.initState();
    _tick = Timer.periodic(const Duration(seconds: 1), (_) {
      if (mounted) setState(() {});
    });
  }

  @override
  void dispose() {
    _tick?.cancel();
    super.dispose();
  }

  /// "14:32" (minutes and seconds).
  static String clockText(Duration left) {
    final s = left.isNegative ? 0 : left.inSeconds;
    final mm = (s ~/ 60).toString();
    final ss = (s % 60).toString().padLeft(2, '0');
    return '$mm:$ss';
  }

  @override
  Widget build(BuildContext context) {
    final l10n = AppLocalizations.of(context);
    final left = widget.endsAt.difference(ref.watch(clockProvider)());
    return Text(
      l10n.timeLeft(clockText(left)),
      textAlign: TextAlign.center,
      style: SynkText.mono.copyWith(color: SynkColors.textMuted),
    );
  }
}

/// The question "Allow these files?" for one waiting batch: the guest's own
/// claim of its device, the sender's address, the count and total size, and
/// the cleaned names. Allow is the one primary action.
class GuestApprovalSheet extends ConsumerWidget {
  const GuestApprovalSheet({super.key, required this.batch});

  final String batch;

  /// Names shown before "and N more".
  static const shownNames = 5;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final l10n = AppLocalizations.of(context);
    final offer = ref.watch(
      guestReceiveProvider.select(
        (s) => s.offers.where((o) => o.batch == batch).firstOrNull,
      ),
    );
    if (offer == null) {
      // Answered or gone: this sheet closes itself.
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (context.mounted) Navigator.of(context).maybePop();
      });
      return const SizedBox.shrink();
    }
    final notifier = ref.read(guestReceiveProvider.notifier);
    final device = offer.device.isEmpty
        ? l10n.guestUnknownDevice
        : offer.device;
    final more = offer.files.length - shownNames;
    return SynkSheet(
      children: [
        Semantics(
          liveRegion: true,
          child: Text(
            l10n.guestAskTitle,
            textAlign: TextAlign.center,
            style: SynkText.titleSmall,
          ),
        ),
        KeyValueGrid(
          entries: [
            (l10n.guestAskDevice, device),
            (l10n.guestAskAddress, offer.from),
            (
              l10n.guestAskFiles,
              [
                l10n.fileCount(offer.files.length),
                formatBytes(l10n, offer.totalBytes),
              ].join(l10n.statusSeparator),
            ),
          ],
        ),
        Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            for (final f in offer.files.take(shownNames))
              Padding(
                padding: const EdgeInsets.symmetric(vertical: SynkSpace.s2),
                child: Row(
                  children: [
                    Expanded(
                      child: MiddleEllipsisText(f.name, style: SynkText.body),
                    ),
                    const SizedBox(width: SynkSpace.s12),
                    Text(
                      formatBytes(l10n, f.size),
                      style: SynkText.monoSmall.copyWith(
                        color: SynkColors.textMuted,
                      ),
                    ),
                  ],
                ),
              ),
            if (more > 0)
              Padding(
                padding: const EdgeInsets.only(top: SynkSpace.s4),
                child: Text(l10n.guestAskMore(more), style: SynkText.caption),
              ),
          ],
        ),
        PrimaryButton(
          label: l10n.guestAllow,
          onPressed: () async {
            final error = await notifier.allow(offer);
            if (!context.mounted) return;
            if (error != null) {
              showSynkToast(
                context,
                error.code == EngineErrorCode.storageFull
                    ? l10n.guestNoSpace
                    : errorSentence(error.message),
              );
            }
          },
        ),
        SecondaryButton(
          label: l10n.guestDecline,
          onPressed: () => notifier.decline(offer),
        ),
      ],
    );
  }
}

/// Shows the approval sheet for each waiting batch, one at a time, over
/// whatever is open, and only while the app is unlocked (SPEC §4: the prompt
/// appears only while the app is unlocked). Nothing is posted outside the
/// app, so no notification can carry a file name.
class GuestPromptHost extends ConsumerStatefulWidget {
  const GuestPromptHost({super.key, this.lock, required this.child});

  final AppLock? lock;
  final Widget child;

  @override
  ConsumerState<GuestPromptHost> createState() => _GuestPromptHostState();
}

class _GuestPromptHostState extends ConsumerState<GuestPromptHost> {
  bool _showing = false;

  @override
  void initState() {
    super.initState();
    widget.lock?.addListener(_maybeShow);
  }

  @override
  void dispose() {
    widget.lock?.removeListener(_maybeShow);
    super.dispose();
  }

  void _maybeShow() {
    if (!mounted || _showing) return;
    if (!ref.read(engineBootProvider).hasValue) return;
    if (widget.lock?.locked ?? false) return;
    final offers = ref.read(guestReceiveProvider).offers;
    if (offers.isEmpty) return;
    final navigator = synkNavigatorKey.currentState;
    final context = synkNavigatorKey.currentContext;
    if (navigator == null || context == null) {
      WidgetsBinding.instance.addPostFrameCallback((_) => _maybeShow());
      return;
    }
    final batch = offers.first.batch;
    _showing = true;
    showSynkSheet<void>(
      context,
      (_) => GuestApprovalSheet(batch: batch),
      dismissible: false,
    ).whenComplete(() {
      _showing = false;
      if (mounted) _maybeShow();
    });
  }

  @override
  Widget build(BuildContext context) {
    // The guest state needs the engine; the child (the navigator) stays in
    // place whether or not it is up.
    final ready = ref.watch(engineBootProvider.select((b) => b.hasValue));
    if (ready) {
      ref.listen(guestReceiveProvider.select((s) => s.offers.length), (_, _) {
        WidgetsBinding.instance.addPostFrameCallback((_) => _maybeShow());
      });
    }
    return widget.child;
  }
}
