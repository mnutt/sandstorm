// Enumerate both configurations. testAllLogins expands the grain cases at
// module load, so use a separate CommonJS module cache for each configuration.
import assert from 'node:assert/strict';
import {execFileSync} from 'node:child_process';
import {readFileSync} from 'node:fs';
import {test} from 'node:test';

function cases(xfail) {
  const output = execFileSync(process.execPath, ['-e', `
    const hooks = new Set(['before', 'after', 'beforeEach', 'afterEach']);
    for (const dir of ['apps', 'tests']) {
      for (const file of require('node:fs').readdirSync(dir).filter(f => f.endsWith('.js'))) {
        for (const [name, fn] of Object.entries(require('./' + dir + '/' + file))) {
          if (typeof fn === 'function' && !hooks.has(name)) console.log(dir + '/' + file + ' | ' + name);
        }
      }
    }
  `], {cwd:new URL('../../tests/', import.meta.url), env:{...process.env, RUN_XFAIL:String(xfail)}, encoding:'utf8'});
  return output.trim().split('\n');
}

test('each exported Nightwatch case has one Rust coverage assessment', () => {
  const expected = new Set([...cases(false), ...cases(true)]);
  const report = readFileSync(new URL('../../rust-shell/nightwatch-coverage.md', import.meta.url), 'utf8');
  const rows = report.split('\n').filter(line => /^\| (apps|tests)\//.test(line));
  const actual = rows.map(row => {
    const [, file, name, status, evidence] = row.split('|').map(field => field.trim());
    assert.match(status, /^(Rust|Rust RPC|Partial|Gap|Unsupported)$/);
    assert.ok(evidence, row);
    return file + ' | ' + name;
  });
  assert.deepEqual(actual.sort(), [...expected].sort());
});
