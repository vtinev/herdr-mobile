import 'package:flutter_test/flutter_test.dart';
import 'package:herdr_mobile/data/models/machine_profile.dart';

void main() {
  group('Multiplexer.herdrCore', () {
    test('serializes and parses herdr-core service name', () {
      const profile = MachineProfile(
        id: 'm1',
        label: 'WSL',
        host: '192.168.50.33',
        username: 'kali_linux',
        port: 2222,
        backend: Multiplexer.herdrCore,
      );
      final json = profile.toJson();
      expect(json['backend'], 'herdr-core');
      expect(Multiplexer.herdrCore.service, 'herdr-core');
      expect(Multiplexer.herdrCore.label, 'herdr-core');

      final parsed = MachineProfile.fromJson(json);
      expect(parsed.backend, Multiplexer.herdrCore);
    });

    test('default herdr backend omits backend key in JSON', () {
      const profile = MachineProfile(
        id: 'm2',
        label: 'Box',
        host: '10.0.0.1',
        username: 'dev',
      );
      final json = profile.toJson();
      expect(json.containsKey('backend'), isFalse);
      expect(MachineProfile.fromJson(json).backend, Multiplexer.herdr);
    });
  });
}
