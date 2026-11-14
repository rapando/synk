import 'package:flutter_riverpod/flutter_riverpod.dart';

/// The time for row times ("now", "14:02", "Tue"); fixed in golden tests.
final clockProvider = Provider<DateTime Function()>((ref) => DateTime.now);
