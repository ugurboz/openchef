// Install methods: before the first release only building from source shows (D-088).
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { installMethods } from '../src/lib/install.ts';

test('before the release only the source build shows', () => {
  const methods = installMethods(false);
  assert.deepEqual(methods.map((m) => m.id), ['source']);
  for (const m of methods) assert.doesNotMatch(m.command, /brew|installer/);
});

test('after the release every channel shows, in order', () => {
  const methods = installMethods(true);
  assert.deepEqual(methods.map((m) => m.id), ['brew', 'script', 'powershell', 'source']);
  const cmd = Object.fromEntries(methods.map((m) => [m.id, m.command]));
  assert.equal(cmd.brew, 'brew install ugurboz/tap/openchef');
  assert.ok(cmd.script.startsWith("curl --proto '=https' --tlsv1.2 -LsSf https://github.com/ugurboz/openchef/releases/latest/download/openchef-installer.sh | sh"));
  assert.ok(cmd.powershell.startsWith('powershell -ExecutionPolicy Bypass -c "irm https://github.com/ugurboz/openchef/releases/latest/download/openchef-installer.ps1 | iex"'));
  assert.equal(cmd.source, 'cargo install --git https://github.com/ugurboz/openchef --locked openchef');
});
