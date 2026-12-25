'use strict';
const fs = require('node:fs');
const path = require('node:path');
const project = fs.realpathSync(process.argv[2] || '.');
if (!fs.statSync(project).isDirectory()) throw new Error('Expected a project directory');
const argv = [process.execPath, path.join(__dirname, 'status.cjs'), project];
fs.writeFileSync('freefall-t3.toml', [
  '[actions.t3-status]',
  'description = "Count T3 threads and running Codex threads for the configured project"',
  'argv = ' + JSON.stringify(argv), ''
].join('\n'), { flag: 'wx' });
