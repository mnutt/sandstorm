// Each named case starts with a fresh installation. The unnamed run covers
// the default recovery flow and starts with an open test grain.
const withTestGrain = [
  'managed-dns', 'rust-only', 'api-sessions',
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
  if (process.argv.length === 2) console.log([...withTestGrain, ...withoutTestGrain].join('\n'));
  else needsTestGrain(process.argv[2]);
}
