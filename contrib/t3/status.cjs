'use strict';

const { execFileSync } = require('node:child_process');
const path = require('node:path');

function summarize(rows) {
  if (!Array.isArray(rows) || rows.some(row => typeof row?.status !== 'string')) {
    throw new Error('Unexpected T3 response');
  }
  const running = rows.filter(row => row.status === 'running');
  const codex = running.filter(row => row.providerInstanceId === 'codex');
  return 'T3: ' + rows.length + ' threads, ' + running.length +
    ' running (' + codex.length + ' on default Codex provider).';
}

function status(project, run = execFileSync) {
  if (!project || !path.isAbsolute(project)) return 'T3: specify an absolute project path.';
  try {
    // Only the working directory varies. Never interpolate project or screen text into cmd.
    const output = run(path.join(process.env.SystemRoot, 'System32', 'cmd.exe'),
      ['/d', '/s', '/c', '""%USERPROFILE%\\.t3\\bin\\t3.cmd" thread list --json"'],
      { cwd: project, windowsVerbatimArguments: true, windowsHide: true,
        timeout: 2200, maxBuffer: 8 * 1024 * 1024, encoding: 'utf8',
        stdio: ['ignore', 'pipe', 'ignore'] });
    return summarize(JSON.parse(output));
  } catch {
    return 'T3 status unavailable. Check the project path and T3 desktop app.';
  }
}

if (require.main === module) console.log(status(process.argv[2]));
module.exports = { summarize, status };
