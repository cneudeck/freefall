'use strict';
const { execFileSync } = require('node:child_process');
const path = require('node:path');

// Callers pass fixed or validated arguments only. Never put project paths or request text in cmd.
module.exports = function t3(args, project, timeout, input, run = execFileSync) {
  return run(path.join(process.env.SystemRoot, 'System32', 'cmd.exe'),
    ['/d', '/s', '/c', '""%USERPROFILE%\\.t3\\bin\\t3.cmd" ' + args + '"'],
    { cwd: project, windowsVerbatimArguments: true, windowsHide: true,
      timeout, maxBuffer: 8 * 1024 * 1024, encoding: 'utf8', input,
      stdio: [input === undefined ? 'ignore' : 'pipe', 'pipe', 'ignore'] });
};
