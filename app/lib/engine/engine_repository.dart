import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../src/rust/api/engine.dart' as bridge;

/// The app's only entry point to the Rust engine. Widgets use the providers
/// below and never import the generated bindings directly.
class EngineRepository {
  const EngineRepository();

  String engineVersion() => bridge.engineVersion();
}

final engineRepositoryProvider = Provider<EngineRepository>(
  (ref) => const EngineRepository(),
);

final engineVersionProvider = Provider<String>(
  (ref) => ref.watch(engineRepositoryProvider).engineVersion(),
);
