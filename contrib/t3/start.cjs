'use strict';
const fs = require('node:fs');
const path = require('node:path');
const t3 = require('./t3.cjs');

// status.cjs finds delegated threads by this title prefix.
const PREFIX = 'Voice task: ';

function start(project, model, text, run) {
  if (!project || !path.isAbsolute(project)) return 'T3: specify an absolute project path.';
  if (!/^[\w.-]+$/.test(model || '')) return 'T3: specify a Codex model.';
  const task = (text || '').trim();
  if (!task) return 'T3: no task was given.';
  try {
    const output = t3('thread start --provider codex --model ' + model + ' --json . -',
      project, 9000, PREFIX + task, run);
    if (typeof JSON.parse(output)?.threadId !== 'string') throw new Error('Unexpected T3 response');
    return 'Codex started in ' + path.basename(project) + '. Follow it in T3 Code.';
  } catch {
    // The request may have arrived before the failure, so a blind retry could start it twice.
    return 'T3 did not confirm the start. Do not retry. Ask the user to check T3 Code.';
  }
}

if (require.main === module) console.log(start(process.argv[2], process.argv[3], fs.readFileSync(0, 'utf8')));
module.exports = { PREFIX, start };
