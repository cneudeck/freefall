'use strict';
const fs = require('node:fs');
const path = require('node:path');

function profile(model, projects) {
  if (!/^[\w.-]+$/.test(model || '') || !projects.length) {
    throw new Error('Usage: node configure.cjs <codex-model> <project-directory>...');
  }
  const names = new Set();
  // Top-level keys must come before the first table.
  const agents = 'agents = ' +
    JSON.stringify([process.execPath, path.join(__dirname, 'agents.cjs'), ...projects]) + '\n';
  return [agents, ...projects.flatMap(project => {
    const label = path.basename(project).replace(/[^\w .-]/g, '');
    const name = label.toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-+|-+$/g, '').slice(0, 36);
    if (!name || names.has(name)) throw new Error('Give each project folder a distinct name: ' + project);
    names.add(name);
    const action = (id, description, args, extra = []) => [
      '[actions."' + id + ' ' + name + '"]',
      'description = ' + JSON.stringify(description),
      'argv = ' + JSON.stringify([process.execPath, path.join(__dirname, args[0]), project, ...args.slice(1)]),
      ...extra, ''];
    return [
      ...action('t3-status', 'Count T3 threads in ' + label.slice(0, 60) + ' and report the latest voice task',
        ['status.cjs']),
      ...action('codex', 'Start a Codex agent with full access in ' + label.slice(0, 60),
        ['start.cjs', model], ['input = true'])];
  })].join('\n');
}

if (require.main === module) {
  const projects = process.argv.slice(3).map(p => fs.realpathSync(p));
  if (projects.some(p => !fs.statSync(p).isDirectory())) throw new Error('Expected project directories');
  fs.writeFileSync('freefall-t3.toml', profile(process.argv[2], projects), { flag: 'wx' });
}
module.exports = { profile };
