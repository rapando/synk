import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart';

import '../components/components.dart';
import '../engine/error_text.dart';
import '../engine/models.dart';
import '../engine/providers.dart';
import '../engine/repositories.dart';
import '../l10n/app_localizations.dart';
import '../lock/lock_screen.dart';
import '../state/device_descriptor.dart';
import '../state/platform_info.dart';
import '../state/recovery.dart';
import '../theme/glyphs.dart';
import '../theme/tokens.dart';
import '../theme/tone.dart';
import '../theme/typography.dart';

/// Set up (mockup screen 1): pick a username, one button that triggers the
/// native unlock and registers.
class SetUpScreen extends ConsumerStatefulWidget {
  const SetUpScreen({super.key});

  @override
  ConsumerState<SetUpScreen> createState() => _SetUpScreenState();
}

class _SetUpScreenState extends ConsumerState<SetUpScreen> {
  final _controller = TextEditingController();

  /// The server said this name is taken.
  String? _taken;

  /// Another registration error, as a sentence.
  String? _error;

  /// The device has no screen lock / login password.
  bool _noScreenLock = false;

  /// macOS: Synk couldn't create its key (Secure Enclave or Keychain error);
  /// the engine's technical detail as a sentence.
  String? _keyFailure;
  bool _busy = false;

  @override
  void dispose() {
    _controller.dispose();
    super.dispose();
  }

  UsernameCheck get _check =>
      ref.read(identityRepositoryProvider).validate(_controller.text);

  void _changed(String _) {
    ref.read(recoveryNoticeProvider.notifier).clear();
    setState(() {
      _taken = null;
      _error = null;
    });
  }

  Future<void> _submit() =>
      _run((repo, name, device) => repo.register(name, device: device));

  /// Asks the administrator to give the taken name to this device, after a
  /// confirmation.
  Future<void> _recover() async {
    final name = _taken;
    if (name == null || _busy) return;
    final l10n = AppLocalizations.of(context);
    final yes = await showSynkDialog<bool>(
      context,
      title: l10n.recoverConfirmTitle(name),
      body: l10n.recoverConfirmBody(name),
      actions: [
        SynkDialogAction(label: l10n.cancel, value: false),
        SynkDialogAction(
          label: l10n.recoverSend,
          value: true,
          emphasised: true,
        ),
      ],
    );
    if (yes != true || !mounted) return;
    await _run(
      (repo, name, device) => repo.recoverUsername(name, device: device),
      recovering: true,
    );
  }

  Future<void> _run(
    Future<Identity> Function(
      IdentityRepository repo,
      String name,
      DeviceDescriptor device,
    )
    call, {
    bool recovering = false,
  }) async {
    final check = _check;
    final name = recovering ? _taken : check.normalized;
    if (name == null || (!recovering && !check.valid) || _busy) return;
    ref.read(recoveryNoticeProvider.notifier).clear();
    setState(() {
      _busy = true;
      _taken = null;
      _error = null;
    });
    try {
      final device = await buildDeviceDescriptor(ref);
      await call(ref.read(identityRepositoryProvider), name, device);
      // The root switches to the app once the identity changes.
      if (mounted) {
        setState(() {
          _noScreenLock = false;
          _keyFailure = null;
        });
      }
    } on EngineError catch (e) {
      if (!mounted) return;
      final macOS = ref.read(isMacOSProvider);
      setState(() {
        _keyFailure = null;
        switch (e.code) {
          case EngineErrorCode.usernameTaken:
            _taken = name;
          // Nobody has the name any more: Continue registers it.
          case EngineErrorCode.usernameNotTaken:
            break;
          case EngineErrorCode.unlockCancelled:
            break;
          // Only "no screen lock or login password" (SPEC §11).
          case EngineErrorCode.keyUnavailable:
            _noScreenLock = true;
          case EngineErrorCode.keyStore when macOS:
            _noScreenLock = false;
            _keyFailure = errorSentence(e.message);
          default:
            _error = errorSentence(e.message);
        }
      });
    } finally {
      if (mounted) setState(() => _busy = false);
    }
  }

  @override
  Widget build(BuildContext context) {
    final l10n = AppLocalizations.of(context);
    final macOS = ref.watch(isMacOSProvider);
    final iOS = ref.watch(isIOSProvider);
    final info = ref.watch(deviceInfoProvider).value;
    final biometrics = info?.biometrics ?? true;
    final check = _check;
    final text = _controller.text.trim();

    final String? problem;
    if (_taken case final taken?) {
      problem = l10n.usernameTaken(taken);
    } else if (text.isNotEmpty && !check.valid) {
      problem = l10n.usernameRule;
    } else {
      problem = _error;
    }

    // iOS: Touch ID when the plugin reports it; Face ID (or unknown) has no
    // approved wording yet, so plain Continue.
    final buttonLabel = !biometrics
        ? l10n.continuePlain
        : macOS
        ? l10n.continueTouchId
        : iOS
        ? (info?.biometricKind == BiometricKind.touch
              ? l10n.continueTouchId
              : l10n.continuePlain)
        : l10n.continueFingerprint;

    final recoveryNotice = ref.watch(recoveryNoticeProvider);
    final keyFailure = _keyFailure;
    final Widget? notice = keyFailure != null
        ? _KeyFailedNotice(detail: keyFailure)
        : _noScreenLock
        ? NoScreenLockNotice(macOS: macOS, iOS: iOS)
        : null;

    final action = notice != null
        ? Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              notice,
              const SizedBox(height: SynkSpace.s18),
              const _ServerNotice(),
              const SizedBox(height: SynkSpace.s18),
              SecondaryButton(
                label: l10n.tryAgain,
                onPressed: _busy ? null : _submit,
              ),
            ],
          )
        : Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              const _ServerNotice(),
              const SizedBox(height: SynkSpace.s18),
              PrimaryButton(
                label: buttonLabel,
                onPressed: check.valid && !_busy ? _submit : null,
              ),
              const SizedBox(height: SynkSpace.s18),
              Text(
                l10n.setUpFootnote,
                textAlign: TextAlign.center,
                style: SynkText.caption,
              ),
            ],
          );

    final fieldTrailing = text.isEmpty
        ? null
        : problem == null && check.valid
        ? const SynkIcon(SynkGlyph.check, color: SynkColors.emerald)
        : const SynkIcon(SynkGlyph.close, color: SynkColors.rose);

    final top = Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        const Center(child: SynkAppMark()),
        const SizedBox(height: SynkSpace.s24),
        Semantics(
          header: true,
          child: Text(
            l10n.setUpTitle,
            textAlign: TextAlign.center,
            style: SynkText.hero,
          ),
        ),
        const SizedBox(height: SynkSpace.s8),
        Text(
          l10n.setUpSubtitle,
          textAlign: TextAlign.center,
          style: SynkText.body.copyWith(
            color: SynkColors.textMuted,
            fontSize: 15,
          ),
        ),
        const SizedBox(height: SynkSpace.s28),
        SynkTextField(
          controller: _controller,
          prefix: '@',
          hintText: l10n.usernamePlaceholder,
          semanticLabel: l10n.usernameLabel,
          autofocus: true,
          trailing: fieldTrailing,
          onChanged: _changed,
          onSubmitted: (_) => _submit(),
          textInputAction: TextInputAction.done,
        ),
        if (recoveryNotice != null) ...[
          const SizedBox(height: SynkSpace.s12),
          NoticeBanner(
            text: recoveryNotice == RecoveryState.rejected
                ? l10n.recoveryRejected
                : l10n.recoveryClosed,
            tone: recoveryNotice == RecoveryState.rejected
                ? SynkTone.failed
                : SynkTone.waiting,
          ),
        ],
        if (problem != null) ...[
          const SizedBox(height: SynkSpace.s8),
          Semantics(
            liveRegion: true,
            child: Text(
              problem,
              style: SynkText.caption.copyWith(color: SynkTone.failed.color),
            ),
          ),
        ],
        if (_taken case final taken?)
          Align(
            alignment: AlignmentDirectional.centerStart,
            child: TextButton(
              onPressed: _busy ? null : _recover,
              style: TextButton.styleFrom(
                minimumSize: const Size(0, SynkSizes.tapTarget),
                padding: EdgeInsets.zero,
                foregroundColor: SynkColors.textHigh,
                textStyle: SynkText.button,
              ),
              child: Text(l10n.recoverUsername(taken)),
            ),
          ),
      ],
    );

    return Scaffold(
      backgroundColor: SynkColors.canvas,
      body: SafeArea(
        child: LayoutBuilder(
          builder: (context, constraints) {
            final wide = constraints.maxWidth >= SynkSizes.desktopBreakpoint;
            return Center(
              child: ConstrainedBox(
                constraints: const BoxConstraints(
                  maxWidth: SynkSizes.formColumn,
                ),
                child: wide
                    ? SingleChildScrollView(
                        padding: const EdgeInsets.all(SynkSpace.gutter),
                        child: Column(
                          mainAxisSize: MainAxisSize.min,
                          crossAxisAlignment: CrossAxisAlignment.stretch,
                          children: [
                            top,
                            const SizedBox(height: SynkSpace.s32),
                            action,
                          ],
                        ),
                      )
                    : Padding(
                        padding: const EdgeInsets.fromLTRB(
                          SynkSpace.gutter,
                          SynkSpace.s48,
                          SynkSpace.gutter,
                          SynkSpace.gutter,
                        ),
                        child: CustomScrollView(
                          slivers: [
                            SliverFillRemaining(
                              hasScrollBody: false,
                              child: Column(
                                crossAxisAlignment: CrossAxisAlignment.stretch,
                                children: [
                                  top,
                                  const Spacer(),
                                  const SizedBox(height: SynkSpace.s18),
                                  action,
                                ],
                              ),
                            ),
                          ],
                        ),
                      ),
              ),
            );
          },
        ),
      ),
    );
  }
}

/// What the server operator can see, said once before the account exists.
/// Calm and muted: information, not a warning. Only on this screen.
class _ServerNotice extends StatelessWidget {
  const _ServerNotice();

  @override
  Widget build(BuildContext context) => Row(
    crossAxisAlignment: CrossAxisAlignment.start,
    children: [
      const Padding(
        padding: EdgeInsets.only(top: SynkSpace.s2),
        child: SynkIcon(SynkGlyph.info, color: SynkColors.textMuted),
      ),
      const SizedBox(width: SynkSpace.s10),
      Expanded(
        child: Text(
          AppLocalizations.of(context).setUpServerNotice,
          style: SynkText.caption,
        ),
      ),
    ],
  );
}

/// "Synk couldn't create its key on this Mac." and the technical detail in a
/// muted line (same layout as [NoScreenLockNotice]).
class _KeyFailedNotice extends StatelessWidget {
  const _KeyFailedNotice({required this.detail});

  final String detail;

  @override
  Widget build(BuildContext context) {
    final l10n = AppLocalizations.of(context);
    return Semantics(
      liveRegion: true,
      child: Column(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Text(
            l10n.keyCreateFailedMac,
            textAlign: TextAlign.center,
            style: SynkText.body,
          ),
          const SizedBox(height: SynkSpace.s6),
          Text(detail, textAlign: TextAlign.center, style: SynkText.caption),
        ],
      ),
    );
  }
}
