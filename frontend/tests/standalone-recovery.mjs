import {test} from 'node:test';
import {prepareRecovery, runRecovery, closeMongo} from './recovery.mjs';

test('Standalone recovery · ' + (process.env.RUST_RECOVERY_CASE || 'default'), async t => {
  t.after(closeMongo);
  const directory = process.env.SANDSTORM_DIR;
  const keys = await prepareRecovery(directory);
  await runRecovery(directory, keys);
});
