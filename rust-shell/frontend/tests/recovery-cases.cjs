// Each named case starts with a fresh installation. The unnamed run covers
// the default recovery flow and starts with an open test grain.
const withTestGrain = [
  'managed-dns', 'rust-only', 'api-sessions', 'maintenance',
  'powerbox', 'powerbox-query', 'inbound-network', 'outbound-network',
  'grain-debug-log', 'cold-activity', 'scheduled-jobs', 'web-publishing', 'grain-links', 'notifications', 'backgrounding',
];
const withoutTestGrain = ['backend-restore', 'autoupdate', 'app-hooks', 'account-profile', 'account-suspension', 'collections-click', 'roundcube', 'login-providers', 'dev-mounts'];

function needsTestGrain(name) {
  // The default run includes cold owner open and billing-disabled Powerbox.
  // The billing-enabled Powerbox run also checks guest referral credit.
  const focused = ['cold-owner-open', 'powerbox-disabled-billing', 'guest-referral'];
  if (!name || focused.includes(name) || withTestGrain.includes(name)) return true;
  if (withoutTestGrain.includes(name)) return false;
  throw new Error(`Unknown Rust recovery case: ${name}`);
}

module.exports = { needsTestGrain };

if (require.main === module) {
  const interop = process.env.RUST_TEST_INTEROP === '1';
  const needsMeteorApp = ['app-hooks', 'account-profile'];
  // The dual-shell default continues through maintenance after the login handoff.
  const enabled = name => interop ? name !== 'maintenance'
    : process.env.SANDSTORM_METEOR_TESTAPP_PATH || !needsMeteorApp.includes(name);
  if (process.argv.length === 2) {
    console.log([...withTestGrain, ...withoutTestGrain].filter(enabled).join('\n'));
  } else {
    needsTestGrain(process.argv[2]);
    if (!interop && !enabled(process.argv[2])) throw new Error('Set SANDSTORM_METEOR_TESTAPP_PATH to the Meteor test grain SPK for this case');
  }
}
