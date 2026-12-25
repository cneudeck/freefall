'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const { status, summarize } = require('./status.cjs');
const { start } = require('./start.cjs');
const { profile } = require('./configure.cjs');

test('reports counts without disclosing thread content', () => {
  assert.equal(summarize([
    { status: 'running', providerInstanceId: 'codex', title: 'private' },
    { status: 'running', providerInstanceId: 'other' },
    { status: 'idle', providerInstanceId: 'codex' }
  ]), 'T3: 3 threads, 2 running (1 on default Codex provider).');
  assert.match(summarize([]), /0 threads, 0 running/);
});

test('reports only the state of the newest voice task', () => {
  const rows = [
    { status: 'running', title: 'private' },
    { status: 'completed', title: 'Voice task: secret' },
    { status: 'failed', title: 'Voice task: older' }];
  assert.match(summarize(rows), /Latest voice task: completed\.$/);
  assert.doesNotMatch(summarize(rows), /secret|private/);
  rows[1].waitingForInput = true;
  assert.match(summarize(rows), /Latest voice task: waiting for you\.$/);
});

test('does not send CLI errors or malformed output to the screen', () => {
  for (const run of [() => { throw Error('private'); }, () => 'private', () => '[{}]']) {
    assert.equal(status(__dirname, run), 'T3 status unavailable. Check the project path and T3 desktop app.');
  }
  for (const run of [() => { throw Error('private'); }, () => 'private', () => '{}']) {
    assert.match(start(__dirname, 'm', 'task', run), /^T3 did not confirm the start\. Do not retry/);
  }
});

test('sends the task on stdin and never on the command line', () => {
  const calls = [];
  const run = (...call) => { calls.push(call); return '{"threadId":"t"}'; };
  const task = 'fix "it" & calc.exe %PATH%';
  assert.match(start(__dirname, 'gpt-1.2-x', task, run), /^Codex started in t3\./);
  const [, args, options] = calls[0];
  assert.ok(!args.join(' ').includes('calc'));
  assert.equal(options.input, 'Voice task: ' + task);
  assert.equal(options.cwd, __dirname);
  for (const [project, model, text] of [
    ['relative', 'm', 'x'], [__dirname, 'm & calc', 'x'], [__dirname, undefined, 'x'], [__dirname, 'm', '  ']]) {
    assert.match(start(project, model, text, run), /^T3: /);
  }
  assert.equal(calls.length, 1);
});

test('requires approval for every generated Codex action', () => {
  const text = profile('m', ['C:\\code\\Plan Mark', 'C:\\code\\b_c']);
  assert.match(text, /\[actions\."codex plan-mark"\]\n.*\nargv = .*\ninput = true\n/);
  assert.equal(text.match(/input = true/g).length, 2);
  assert.equal(text.match(/\[actions\."t3-status /g).length, 2);
  assert.throws(() => profile('m', ['C:\\a\\x', 'C:\\b\\X']), /distinct/);
  assert.throws(() => profile('m', []), /Usage/);
});
