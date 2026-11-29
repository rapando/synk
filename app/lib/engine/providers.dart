import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../platform/send_sources.dart';

import 'engine_backend.dart';
import 'engine_store.dart';
import 'models.dart';
import 'repositories.dart';

/// A started engine and where it saves received files.
class StartedEngine {
  const StartedEngine({required this.backend, required this.saveDir});

  final EngineBackend backend;

  /// Directory received files are saved to (shown on You).
  final String saveDir;
}

/// Why the engine did not start; [detail] is safe to show.
class EngineStartFailure implements Exception {
  const EngineStartFailure(this.detail);

  final String detail;

  @override
  String toString() => 'EngineStartFailure($detail)';
}

/// A release build made without `SYNK_SERVER_URL` (no `SYNK_DOMAIN` in CI):
/// the start screen tells the user to download Synk from their server's page
/// instead of showing a technical error.
class EngineNoServerAddress extends EngineStartFailure {
  const EngineNoServerAddress() : super('SYNK_SERVER_URL is not set');
}

/// Starts the engine (loads the native library, opens the store, …). Override
/// it in the root `ProviderScope`: `main.dart` with the native start, tests
/// with a `FakeEngine`.
typedef EngineStarter = Future<StartedEngine> Function();

final engineStarterProvider = Provider<EngineStarter>(
  (ref) => throw StateError(
    'engineStarterProvider is not set: override it in the root ProviderScope',
  ),
);

/// The engine start, run once after the first frame (the splash) and again on
/// "Try again". Never retried by itself.
class EngineBoot extends AsyncNotifier<StartedEngine> {
  @override
  Future<StartedEngine> build() => ref.watch(engineStarterProvider)();

  /// "Try again" after a failed start.
  Future<void> retry() async {
    state = const AsyncLoading();
    state = await AsyncValue.guard(() => ref.read(engineStarterProvider)());
  }
}

final engineBootProvider = AsyncNotifierProvider<EngineBoot, StartedEngine>(
  EngineBoot.new,
  retry: _noRetry,
);

Duration? _noRetry(int count, Object error) => null;

/// The started engine. Read it only once [engineBootProvider] has a value
/// (the app shows the splash until then). Tests may override it directly:
///
/// ```dart
/// ProviderScope(
///   overrides: [engineBackendProvider.overrideWithValue(FakeEngine())],
///   child: …,
/// );
/// ```
final engineBackendProvider = Provider<EngineBackend>(
  (ref) => ref.watch(engineBootProvider).requireValue.backend,
  retry: _noRetry,
);

/// Where received files are saved (null before the engine started).
final saveDirProvider = Provider<String?>(
  (ref) => ref.watch(engineBootProvider).value?.saveDir,
);

/// The one engine state store; it subscribes and loads a snapshot at once.
final engineStoreProvider = Provider<EngineStore>((ref) {
  final store = EngineStore(ref.watch(engineBackendProvider));
  store.start().ignore();
  ref.onDispose(store.dispose);
  return store;
});

final identityRepositoryProvider = Provider<IdentityRepository>(
  (ref) => IdentityRepository(
    ref.watch(engineBackendProvider),
    ref.watch(engineStoreProvider),
  ),
);

final contactsRepositoryProvider = Provider<ContactsRepository>(
  (ref) => ContactsRepository(
    ref.watch(engineBackendProvider),
    ref.watch(engineStoreProvider),
  ),
);

final transfersRepositoryProvider = Provider<TransfersRepository>(
  (ref) => TransfersRepository(
    ref.watch(engineBackendProvider),
    ref.watch(engineStoreProvider),
    observer: ref.watch(sendSourcesProvider),
  ),
);

final albumsRepositoryProvider = Provider<AlbumsRepository>(
  (ref) => AlbumsRepository(
    ref.watch(engineBackendProvider),
    ref.watch(engineStoreProvider),
  ),
);

final guestRepositoryProvider = Provider<GuestRepository>(
  (ref) => GuestRepository(
    ref.watch(engineBackendProvider),
    ref.watch(engineStoreProvider),
  ),
);

final engineLifecycleProvider = Provider<EngineLifecycle>(
  (ref) => EngineLifecycle(
    ref.watch(engineBackendProvider),
    ref.watch(engineStoreProvider),
  ),
);

/// Everything, as it changes. Loading until the first snapshot arrives.
final engineStateProvider = StreamProvider<EngineState>((ref) {
  final store = ref.watch(engineStoreProvider);
  return store.watch().where((_) => store.ready);
});

/// The latest state, or [EngineState.initial] before the first snapshot.
final _stateProvider = Provider<EngineState>(
  (ref) => ref.watch(engineStateProvider).value ?? EngineState.initial,
);

final identityProvider = Provider<Identity>(
  (ref) => ref.watch(_stateProvider.select((s) => s.identity)),
);

final linkInfoProvider = Provider<LinkInfo>(
  (ref) => ref.watch(_stateProvider.select((s) => s.link)),
);

final contactsProvider = Provider<ContactsState>(
  (ref) => ref.watch(_stateProvider.select((s) => s.contacts)),
);

/// Every send (running and history), oldest first.
final transfersProvider = Provider<List<Transfer>>(
  (ref) => ref.watch(_stateProvider.select((s) => s.transfers)),
);

/// This device is on a metered network (mobile data). The app tells the
/// engine through `EngineLifecycle.setMetered` from the platform's
/// connectivity (`platform/platform_integration.dart`).
final albumsProvider = Provider<List<Album>>(
  (ref) => ref.watch(_stateProvider.select((s) => s.albums)),
);

/// Every file of one album (see [EngineState.albumFiles]).
final albumFilesProvider = Provider.family<List<AlbumFile>, String>(
  (ref, id) => ref.watch(_stateProvider.select((s) => s.albumFiles(id))),
);

final meteredProvider = Provider<bool>(
  (ref) => ref.watch(_stateProvider.select((s) => s.metered)),
);

/// One send by id (null if unknown or deleted).
final transferProvider = Provider.family<Transfer?, String>(
  (ref, id) => ref.watch(_stateProvider.select((s) => s.transfer(id))),
);

/// Transfer details (speed, route, compression, bytes via the hold store,
/// held expiry) for one send, read again whenever the send changes. The engine
/// re-sends a send when its details change (progress, hold progress,
/// compression), at most ten times a second.
final transferDetailsProvider = FutureProvider.autoDispose
    .family<TransferDetails, String>((ref, id) {
      ref.watch(transferProvider(id));
      return ref.watch(transfersRepositoryProvider).details(id);
    });

/// The conversation with one contact, oldest first.
final conversationProvider = Provider.family<List<Transfer>, String>(
  (ref, username) => ref
      .watch(transfersProvider)
      .where((t) => t.peer == username && !t.albumOnly)
      .toList(growable: false),
);

/// One-off notices (key-change warning, online/offline, identity reset).
final engineNoticesProvider = StreamProvider<EngineNotice>(
  (ref) => ref.watch(engineStoreProvider).notices,
);
