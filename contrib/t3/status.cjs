'use strict';

const path = require('node:path');
const { PREFIX } = require('./start.cjs');
const t3 = require('./t3.cjs');

function summarize(rows) {
  if (!Array.isArray(rows) || rows.some(row => typeof row?.status !== 'string')) {
    throw new Error('Unexpected T3 response');
  }
  const running = rows.filter(row => row.status === 'running');
  const codex = running.filter(row => row.providerInstanceId === 'codex');
  // T3 lists the newest thread first.
  const task = rows.find(row => row.title?.startsWith(PREFIX));
  return 'T3: ' + rows.length + ' threads, ' + running.length +
    ' running (' + codex.length + ' on default Codex provider).' +
    (task ? ' Latest voice task: ' + (task.waitingForInput ? 'waiting for you' : task.status) + '.' : '');
}

function status(project, run) {
  if (!project || !path.isAbsolute(project)) return 'T3: specify an absolute project path.';
  try {
    return summarize(JSON.parse(t3('thread list --json', project, 2200, undefined, run)));
  } catch {
    return 'T3 status unavailable. Check the project path and T3 desktop app.';
  }
}

if (require.main === module) console.log(status(process.argv[2]));
module.exports = { summarize, status };
