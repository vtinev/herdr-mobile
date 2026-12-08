import 'dart:convert';
import 'dart:typed_data';

import 'package:flutter_test/flutter_test.dart';
import 'package:herdr_mobile/data/models/herdr_models.dart';
import 'package:herdr_mobile/data/models/remote_file.dart';
import 'package:herdr_mobile/data/observed/agy_locator.dart';
import 'package:herdr_mobile/data/observed/session_log_locator.dart';
import 'package:herdr_mobile/data/services/remote_files.dart';

class _FakeFiles implements RemoteFiles {
  _FakeFiles(this._files);

  final Map<String, String> _files;

  @override
  Future<String> home() async => '/home/u';

  @override
  Future<RemoteStat> stat(String path) async {
    final content = _files[path];
    if (content == null) {
      throw const RemoteFileException(RemoteFileErrorKind.notFound, 'not found');
    }
    return RemoteStat(path: path, kind: RemoteEntryKind.file, size: utf8.encode(content).length);
  }

  @override
  Future<Uint8List> read(String path, {int offset = 0, int? length}) async {
    final content = _files[path];
    if (content == null) {
      throw const RemoteFileException(RemoteFileErrorKind.notFound, 'not found');
    }
    final all = Uint8List.fromList(utf8.encode(content));
    final start = offset.clamp(0, all.length);
    final end = length == null ? all.length : (start + length).clamp(start, all.length);
    return Uint8List.sublistView(all, start, end);
  }

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

Pane _pane({String? cwd, String? fgCwd}) => Pane(
  id: 't31',
  workspaceId: 'sp1',
  tabId: 'tb1',
  agent: 'antigravity',
  status: AgentStatus.working,
  cwd: cwd,
  foregroundCwd: fgCwd,
);

void main() {
  test('AgyLocator picks newest conversation matching pane workspace', () async {
    const oldId = '11111111-1111-1111-1111-111111111111';
    const newId = '7a04d462-e5e5-48c0-a503-861688217a43';
    const otherId = '22222222-2222-2222-2222-222222222222';
    final history = [
      jsonEncode({'workspace': '/home/u/proj', 'conversationId': oldId}),
      'not-valid-json',
      jsonEncode({'workspace': '/home/u/proj', 'conversationId': '../escape'}),
      jsonEncode({'workspace': '/home/u/proj/', 'conversationId': newId}),
      jsonEncode({'workspace': '/home/u/other', 'conversationId': otherId}),
    ].join('\n');

    final files = _FakeFiles({
      '/home/u/.gemini/antigravity-cli/history.jsonl': history,
      '/home/u/.gemini/antigravity-cli/brain/$newId/.system_generated/logs/transcript.jsonl': '{}',
      '/home/u/.gemini/antigravity-cli/brain/$otherId/.system_generated/logs/transcript.jsonl': '{}',
    });

    final loc = await AgyLocator().locateWith(files, _pane(cwd: '/home/u/proj'));
    expect(loc, isA<Located>());
    expect(
      (loc as Located).path,
      '/home/u/.gemini/antigravity-cli/brain/$newId/.system_generated/logs/transcript.jsonl',
    );
  });

  test('AgyLocator returns NotYet when no history matches cwd', () async {
    final files = _FakeFiles({'/home/u/.gemini/antigravity-cli/history.jsonl': ''});
    final loc = await AgyLocator().locateWith(files, _pane(cwd: '/home/u/missing'));
    expect(loc, isA<NotYet>());
  });
}
