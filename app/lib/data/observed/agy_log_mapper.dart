import 'dart:collection';
import 'dart:convert';

import '../acp/acp_models.dart';
import '../acp/background/background_work.dart';
import 'log_mapping.dart';
import 'observed_contracts.dart';

/// Maps Antigravity CLI (`agy`) `transcript.jsonl` lines into the
/// [SessionUpdate] stream `AgentSessionState.apply` consumes.
///
/// Entry types mapped:
/// - `USER_INPUT`: extracts `<USER_REQUEST>...</USER_REQUEST>` body (falling
///   back to raw `content`), skipping `<SYSTEM_MESSAGE>`-only notifications.
/// - `PLANNER_RESPONSE`: emits `thinking` (thought), `content` (agent message),
///   and `tool_calls` ([ToolCallStart]). Marks [turnEnded] when a completed
///   response has no `tool_calls`.
/// - `GENERIC`: matches the oldest open tool call (FIFO) and marks it completed
///   with `content` as output.
class AgyLogMapper implements SessionLogMapper {
  static const _titleChars = 120;

  static final _userReqRe = RegExp(r'<USER_REQUEST>\s*([\s\S]*?)\s*</USER_REQUEST>');

  final _seen = <String>{};
  final _open = Queue<String>();
  PendingAsk? _ask;
  var _turnEnded = false;

  @override
  PendingAsk? get pendingAsk => _ask;

  @override
  ProposedPlan? get proposedPlan => null;

  @override
  Set<String> get openToolCalls => Set.unmodifiable(_open);

  @override
  List<SubagentInfo> get subagents => const [];

  @override
  List<BackgroundTask> get backgroundTasks => const [];

  @override
  bool get turnEnded => _turnEnded;

  @override
  void reset() {
    _seen.clear();
    _open.clear();
    _ask = null;
    _turnEnded = false;
  }

  @override
  List<SessionUpdate> map(String line) {
    if (line.isEmpty) return const [];
    final Object? decoded;
    try {
      decoded = jsonDecode(line);
    } on Object {
      return const [];
    }
    if (decoded is! Map<String, dynamic>) return const [];
    try {
      return _mapEntry(decoded, line);
    } on Object {
      return const [];
    }
  }

  List<SessionUpdate> _mapEntry(Json e, String line) {
    final step = e['step_index'];
    final key = step is int ? 's$step' : 'h${fnv(line)}';
    if (!_seen.add(key)) return const [];

    switch (e['type']) {
      case 'USER_INPUT':
        return _userInput(e, key);
      case 'PLANNER_RESPONSE':
        return _plannerResponse(e, key);
      case 'GENERIC':
        return _toolResult(e);
      default:
        return const [];
    }
  }

  List<SessionUpdate> _userInput(Json e, String key) {
    final raw = e['content'];
    if (raw is! String || raw.trim().isEmpty) return const [];
    final match = _userReqRe.firstMatch(raw);
    if (match != null) {
      final text = match.group(1)!.trim();
      if (text.isEmpty) return const [];
      _turnEnded = false;
      _ask = null;
      return [messageUpsert(MessageRole.user, 'u:$key', text)];
    }
    // Skip pure system/background-task notification turns.
    if (raw.contains('<SYSTEM_MESSAGE>')) return const [];
    _turnEnded = false;
    _ask = null;
    return [messageUpsert(MessageRole.user, 'u:$key', raw.trim())];
  }

  List<SessionUpdate> _plannerResponse(Json e, String key) {
    final out = <SessionUpdate>[];
    final thinking = e['thinking'];
    if (thinking is String && thinking.trim().isNotEmpty) {
      out.add(messageUpsert(MessageRole.thought, 't:$key', thinking.trim()));
    }
    final content = e['content'];
    if (content is String && content.trim().isNotEmpty) {
      out.add(messageUpsert(MessageRole.agent, 'a:$key', content.trim()));
    }

    final calls = e['tool_calls'];
    if (calls is List && calls.isNotEmpty) {
      _turnEnded = false;
      for (var i = 0; i < calls.length; i++) {
        final c = calls[i];
        if (c is! Map<String, dynamic>) continue;
        final name = c['name'] is String ? c['name'] as String : 'tool';
        final args = c['arguments'] is Map<String, dynamic> ? c['arguments'] as Map<String, dynamic> : null;
        final id = '$key:$i';
        _open.addLast(id);
        out.add(
          ToolCallStart(
            ToolCall(
              toolCallId: id,
              name: name,
              title: _toolTitle(name, args),
              kind: _toolKind(name),
              status: ToolStatus.inProgress,
              rawInput: args == null ? null : capJson(args),
            ),
          ),
        );
      }
    } else if (e['status'] == 'DONE') {
      _open.clear();
      _ask = null;
      _turnEnded = true;
    }
    return out;
  }

  List<SessionUpdate> _toolResult(Json e) {
    if (_open.isEmpty) return const [];
    final id = _open.removeFirst();
    final content = e['content'];
    final out = content is String ? capText(content) : '';
    return [
      ToolCallPatchUpdate(
        ToolCallPatch(id, {'toolCallId': id, 'status': 'completed', if (out.isNotEmpty) 'rawOutput': out}),
      ),
    ];
  }

  static String _toolTitle(String name, Json? args) {
    final detail = switch (name) {
      'run_command' => args?['toolSummary'] ?? args?['CommandLine'],
      'read_file' || 'write_file' || 'edit_file' => args?['Path'],
      'search_web' => args?['query'],
      _ => null,
    };
    if (detail is String && detail.trim().isNotEmpty) {
      return cutText('$name: ${firstLine(detail.trim())}', _titleChars);
    }
    return cutText(name, _titleChars);
  }

  static ToolKind _toolKind(String name) => switch (name) {
    'run_command' => ToolKind.execute,
    'read_file' => ToolKind.read,
    'write_file' || 'edit_file' => ToolKind.edit,
    'search_web' => ToolKind.search,
    _ => ToolKind.other,
  };
}
