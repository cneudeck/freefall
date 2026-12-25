'use strict';
const path = require('node:path');
const { PREFIX } = require('./start.cjs');
const t3 = require('./t3.cjs');

const DAY = 24 * 60 * 60 * 1000;
// T3 uses "waiting" for background work. waitingForInput means it needs the user.
// Other states were idle or stopped by the user, so they are left out.
const STATES = { queued: 'running', preparing: 'running', starting: 'running', running: 'running',
  waiting: 'running', completed: 'done', failed: 'failed' };

// Freefall's Agents pane: top-level threads that are busy or changed in the last day.
function agents(project, rows, now = Date.now()) {
  if (!Array.isArray(rows)) throw new Error('Unexpected T3 response');
  return rows.flatMap(row => {
    if (typeof row?.threadId !== 'string' || typeof row.status !== 'string') {
      throw new Error('Unexpected T3 response');
    }
    const state = row.waitingForInput ? 'waiting' : STATES[row.status];
    const busy = state === 'waiting' || state === 'running';
    if (!state || row.relationshipToParent === 'subagent' || (!busy && !(now - Date.parse(row.updatedAt) < DAY))) return [];
    const title = String(row.title || 'Untitled');
    return [{
      id: row.threadId,
      project: path.basename(project),
      title: title.startsWith(PREFIX) ? title.slice(PREFIX.length) : title,
      agent: String(row.providerInstanceId || 'agent'),
      state,
      link: /^https:\/\/app\.t3\.codes\/[\w/-]+$/.test(row.link) ? row.link : null
    }];
  });
}

if (require.main === module) {
  // Any failure fails the whole list. A missing project would look like finished work later.
  const list = process.argv.slice(2).map(project => {
    if (!path.isAbsolute(project)) throw new Error('Expected absolute project paths');
    return agents(project, JSON.parse(t3('thread list --json', project, 4000)));
  });
  console.log(JSON.stringify(list.flat()));
}
module.exports = { agents };
