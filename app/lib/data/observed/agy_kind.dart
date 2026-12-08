import 'agy_locator.dart';
import 'agy_log_mapper.dart';
import 'observed_kind.dart';

/// Antigravity CLI (`agy`): locates its live `transcript.jsonl` from
/// `~/.gemini/antigravity-cli/history.jsonl` and maps turns, thinking, and tool
/// calls into the native chat view.
final agyKind = ObservedKind(
  id: 'antigravity',
  label: 'Antigravity',
  newMapper: AgyLogMapper.new,
  locator: AgyLocator(),
);
