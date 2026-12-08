import 'dart:convert';

import '../models/herdr_models.dart';
import '../models/remote_file.dart';
import '../repositories/fleet_agent.dart';
import '../repositories/machine_connection.dart';
import '../services/remote_files.dart';
import 'session_log_locator.dart';

/// Finds an Antigravity (`agy`) pane's transcript JSONL on the remote host by
/// scanning `~/.gemini/antigravity-cli/history.jsonl` newest-first for a
/// matching `workspace` path and validating its UUID `conversationId`.
class AgyLocator implements SessionLogLocator {
  /// The agent has not written a history entry for this workspace yet.
  static const notYetWhy = 'Antigravity hasn’t written a session log for this folder yet.';

  /// Maximum bytes read from the end of `history.jsonl`.
  static const maxHistoryBytes = 256 * 1024;

  static final _uuid = RegExp(r'^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$');

  @override
  bool mayLocate(Pane pane) => FleetAgent.kindOf(pane) == 'antigravity';

  @override
  Future<LogLocation> locate(MachineConnection machine, Pane pane) => locateWith(machine.files, pane);

  Future<LogLocation> locateWith(RemoteFiles files, Pane pane) async {
    final targetCwd = _normPath(pane.foregroundCwd ?? pane.cwd);
    if (targetCwd == null) return const NotYet(notYetWhy);

    final home = await files.home();
    final historyPath = '$home/.gemini/antigravity-cli/history.jsonl';
    final text = await _readTail(files, historyPath);
    if (text == null || text.isEmpty) return const NotYet(notYetWhy);

    final lines = text.split('\n');
    for (var i = lines.length - 1; i >= 0; i--) {
      final raw = lines[i].trim();
      if (raw.isEmpty) continue;
      final Object? decoded;
      try {
        decoded = jsonDecode(raw);
      } on FormatException {
        continue;
      }
      if (decoded is! Map<String, dynamic>) continue;
      final ws = _normPath(decoded['workspace'] as String?);
      if (ws != targetCwd) continue;
      final id = decoded['conversationId'];
      if (id is! String || !_uuid.hasMatch(id)) continue;
      final path = '$home/.gemini/antigravity-cli/brain/$id/.system_generated/logs/transcript.jsonl';
      if (isReadableLogPath(path) && await _exists(files, path)) {
        return Located(path);
      }
    }
    return const NotYet(notYetWhy);
  }

  static String? _normPath(String? raw) {
    if (raw == null) return null;
    final trimmed = raw.trim();
    if (trimmed.isEmpty) return null;
    if (trimmed == '/') return '/';
    return trimmed.endsWith('/') ? trimmed.substring(0, trimmed.length - 1) : trimmed;
  }

  Future<String?> _readTail(RemoteFiles files, String path) async {
    try {
      final stat = await files.stat(path);
      if (stat.kind != RemoteEntryKind.file) return null;
      final size = stat.size ?? 0;
      final offset = size > maxHistoryBytes ? size - maxHistoryBytes : 0;
      final bytes = await files.read(path, offset: offset, length: maxHistoryBytes);
      return utf8.decode(bytes, allowMalformed: true);
    } on RemoteFileException catch (e) {
      if (_absent(e)) return null;
      rethrow;
    }
  }

  Future<bool> _exists(RemoteFiles files, String path) async {
    try {
      final stat = await files.stat(path);
      return stat.kind == RemoteEntryKind.file;
    } on RemoteFileException catch (e) {
      if (_absent(e)) return false;
      rethrow;
    }
  }

  static bool _absent(RemoteFileException e) => switch (e.kind) {
    RemoteFileErrorKind.notFound ||
    RemoteFileErrorKind.permission ||
    RemoteFileErrorKind.notAFile ||
    RemoteFileErrorKind.notADirectory => true,
    RemoteFileErrorKind.tooLarge ||
    RemoteFileErrorKind.invalidPath ||
    RemoteFileErrorKind.unsupported ||
    RemoteFileErrorKind.network ||
    RemoteFileErrorKind.failed => false,
  };
}
