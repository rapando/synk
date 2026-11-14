import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'engine_backend.dart';
import 'engine_store.dart';
import 'models.dart';
import 'repositories.dart';

/// The started engine. Override it in the root `ProviderScope` with the
/// `NativeEngine` the app started (or a `FakeEngine` in tests):
///
/// ```dart
/// final engine = await NativeEngine.start(config, keys: platformKeys);
/// runApp(ProviderScope(
///   overrides: [engineBackendProvider.overrideWithValue(engine)],
///   child: const SynkApp(),
/// ));
/// ```
final engineBackendProvider = Provider<EngineBackend>(
  (ref) => throw StateError(
    'engineBackendProvider is not set: start the engine and override it',
  ),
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
      .where((t) => t.peer == username)
      .toList(growable: false),
);

/// One-off notices (key-change warning, online/offline, identity reset).
final engineNoticesProvider = StreamProvider<EngineNotice>(
  (ref) => ref.watch(engineStoreProvider).notices,
);
