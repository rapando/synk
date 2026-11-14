import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../engine/providers.dart';
import 'platform_integration.dart';

/// Starts the engine and the platform integration from [container] itself,
/// not only from the widget tree.
///
/// Held-file wake-up (task 18): an Android push can start this isolate with
/// no window, where no frame (and so no widget build) may come. The engine
/// start, its first snapshot, and [platformIntegrationProvider] (which starts
/// the transfer service once the held download moves) then still run. With a
/// window, the widget tree watches the same providers: nothing runs twice.
void keepEngineRunning(ProviderContainer container) {
  var integrated = false;
  var watching = false;
  void watchState() {
    if (watching) return;
    watching = true;
    container.listen<bool>(engineStateProvider.select((s) => s.hasValue), (
      _,
      ready,
    ) {
      if (!ready || integrated) return;
      integrated = true;
      container.listen<void>(platformIntegrationProvider, (_, _) {});
    }, fireImmediately: true);
  }

  container.listen(engineBootProvider, (_, boot) {
    if (boot.hasValue) watchState();
  }, fireImmediately: true);
}
