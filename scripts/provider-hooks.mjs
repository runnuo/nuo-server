// Invoke compiled guests without a network or any user credentials.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

function run(path, hook, input, body, status = 200) {
  const module = new WebAssembly.Module(readFileSync(path));
  const calls = [];
  const read = (p, n) => Buffer.from(guest.memory.buffer, p, n).toString();
  function allocate(value) {
    const bytes = Buffer.from(JSON.stringify(value));
    const ptr = guest.nuo_alloc(bytes.length);
    new Uint8Array(guest.memory.buffer, ptr, bytes.length).set(bytes);
    return [ptr, bytes.length];
  }
  const guest = new WebAssembly.Instance(module, { nuo_host: {
    http_request(p, n, ptr, len) {
      calls.push(JSON.parse(read(p, n)));
      const [address, size] = allocate({ status, headers: {}, body: JSON.stringify(body) });
      const view = new DataView(guest.memory.buffer);
      view.setInt32(ptr, address, true);
      view.setInt32(len, size, true);
      return 0;
    },
    now_ms: () => 11n, random_u64: () => 42n, log() {},
    last_error: () => -2, state_get: () => -2, env_get: () => -2, state_set: () => 0,
  }}).exports;
  const request = allocate({ hook, input });
  const result = guest.nuo_provider_call(...request);
  const ptr = Number(result >> 32n), size = Number(result & 0xffffffffn);
  const response = JSON.parse(read(ptr, size));
  guest.nuo_dealloc(...request);
  guest.nuo_dealloc(ptr, size);
  return { calls, response };
}

export function check(file, fixtures) {
  for (const [hook, input, body] of fixtures) {
    const actual = run(file, hook, input, body);
    assert.ok('ok' in actual.response, hook);
    assert.ok('err' in run(file, hook, {}, body).response);
    if (body) assert.ok('err' in run(file, hook, input, body, 403).response);
  }
  console.log(fixtures.length + ' offline provider fixtures passed');
}
