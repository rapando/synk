import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../engine/models.dart';

/// How often the waiting screen asks whether the administrator answered.
final recoveryPollIntervalProvider = Provider<Duration>(
  (ref) => const Duration(seconds: 30),
);

/// Why the user is back on Set up after a request: [RecoveryState.rejected]
/// or [RecoveryState.closed]. Cleared once shown and dismissed.
class RecoveryNoticeNotifier extends Notifier<RecoveryState?> {
  @override
  RecoveryState? build() => null;

  void show(RecoveryState state) => this.state = state;
  void clear() => state = null;
}

final recoveryNoticeProvider =
    NotifierProvider<RecoveryNoticeNotifier, RecoveryState?>(
      RecoveryNoticeNotifier.new,
    );
