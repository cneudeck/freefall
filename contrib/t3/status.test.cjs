'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const { status, summarize } = require('./status.cjs');

test('reports counts without disclosing thread content', () => {
  assert.equal(summarize([
    { status: 'running', providerInstanceId: 'codex', title: 'private' },
    { status: 'running', providerInstanceId: 'other' },
    { status: 'idle', providerInstanceId: 'codex' }
  ]), 'T3: 3 threads, 2 running (1 on default Codex provider).');
  assert.match(summarize([]), /0 threads, 0 running/);
});

test('does not send CLI errors or malformed output to the screen', () => {
  for (const run of [() => { throw Error('private'); }, () => 'private', () => '[{}]']) {
    assert.equal(status(__dirname, run), 'T3 status unavailable. Check the project path and T3 desktop app.');
  }
});
