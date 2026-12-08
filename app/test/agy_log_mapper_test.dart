import 'dart:convert';

import 'package:flutter_test/flutter_test.dart';
import 'package:herdr_mobile/data/acp/acp_models.dart';
import 'package:herdr_mobile/data/observed/agy_log_mapper.dart';

void main() {
  test('extracts USER_REQUEST, skips SYSTEM_MESSAGE, maps planner replies and tools', () {
    final m = AgyLogMapper();

    // 1. User message with wrapper tags and metadata footer.
    final u = m.map(
      jsonEncode({
        'step_index': 0,
        'type': 'USER_INPUT',
        'content': '<USER_REQUEST>\nFix the bug\n</USER_REQUEST>\n<ADDITIONAL_METADATA>time</ADDITIONAL_METADATA>',
      }),
    );
    expect(u.length, 1);
    final um = u.first as MessageUpsert;
    expect(um.role, MessageRole.user);
    expect((um.content.first as TextBlock).text, 'Fix the bug');
    expect(m.turnEnded, isFalse);

    // 2. System message notification is ignored.
    final sys = m.map(
      jsonEncode({
        'step_index': 1,
        'type': 'USER_INPUT',
        'content': '<SYSTEM_MESSAGE>Task finished</SYSTEM_MESSAGE>',
      }),
    );
    expect(sys, isEmpty);

    // 3. Planner response with thinking + tool call.
    final p1 = m.map(
      jsonEncode({
        'step_index': 2,
        'type': 'PLANNER_RESPONSE',
        'status': 'DONE',
        'thinking': 'Checking file first.',
        'tool_calls': [
          {
            'name': 'read_file',
            'arguments': {'Path': '/a/b.dart'},
          },
        ],
      }),
    );
    expect(p1.whereType<MessageUpsert>().first.role, MessageRole.thought);
    expect(p1.whereType<ToolCallStart>().length, 1);
    expect(m.openToolCalls, {'s2:0'});
    expect(m.turnEnded, isFalse);

    // 4. Tool output resolves oldest open tool call.
    final r1 = m.map(jsonEncode({'step_index': 3, 'type': 'GENERIC', 'content': 'file contents'}));
    expect(r1.whereType<ToolCallPatchUpdate>().length, 1);
    expect(m.openToolCalls, isEmpty);

    // 5. Final planner response with no tool_calls ends the turn.
    final p2 = m.map(
      jsonEncode({
        'step_index': 4,
        'type': 'PLANNER_RESPONSE',
        'status': 'DONE',
        'content': 'Done fixing.',
      }),
    );
    expect(p2.whereType<MessageUpsert>().first.role, MessageRole.agent);
    expect(m.turnEnded, isTrue);

    // 6. Malformed line never throws.
    expect(m.map('{broken json'), isEmpty);
  });
}
