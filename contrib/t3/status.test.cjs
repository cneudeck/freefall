'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const { status, summarize } = require('./status.cjs');
const { start } = require('./start.cjs');
const { profile } = require('./configure.cjs');
const { agents } = require('./agents.cjs');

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
  assert.match(text, /^agents = \[.*agents\.cjs.*Plan Mark.*b_c"\]\n/);
  assert.equal(text.match(/\[actions\."t3-status /g).length, 2);
  assert.throws(() => profile('m', ['C:\\a\\x', 'C:\\b\\X']), /distinct/);
  assert.throws(() => profile('m', []), /Usage/);
});

test('lists busy and recent top-level agents', () => {
  const now = Date.parse('2026-12-24T12:00:00Z');
  const row = (threadId, status, extra) => ({
    threadId, status, title: threadId, providerInstanceId: 'codex', updatedAt: '2026-12-24T11:00:00Z', ...extra });
  const old = { updatedAt: '2026-12-20T00:00:00Z' };
  const list = agents('C:\\code\\App', [
    row('a', 'running', old),
    row('b', 'completed', { waitingForInput: true, ...old }),
    row('c', 'waiting'),
    row('d', 'completed', { title: 'Voice task: fix it', link: 'https://app.t3.codes/threads/x-1/y' }),
    row('e', 'failed', { link: 'file:///C:/x.exe' }),
    row('f', 'running', { parentThreadId: 'a', relationshipToParent: 'fork' }),
    row('hidden-child', 'running', { parentThreadId: 'a', relationshipToParent: 'subagent' }),
    row('hidden-old', 'completed', old),
    row('hidden-idle', 'idle'),
    row('hidden-stopped', 'interrupted')
  ], now);
  assert.deepEqual(list.map(a => a.id + ':' + a.state),
    ['a:running', 'b:waiting', 'c:running', 'd:done', 'e:failed', 'f:running']);
  assert.deepEqual(list[3], { id: 'd', project: 'App', title: 'fix it', agent: 'codex', state: 'done',
    link: 'https://app.t3.codes/threads/x-1/y' });
  assert.equal(list[4].link, null);
  assert.throws(() => agents('C:\\code\\App', [{}], now));
});
