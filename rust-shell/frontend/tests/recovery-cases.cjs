// Each named case starts with a fresh installation. The unnamed run covers
// the default recovery flow and starts with an open test grain.
const withTestGrain = [
  'managed-dns', 'rust-only', 'api-sessions', 'cold-owner-open', 'guest-referral',
  'powerbox', 'powerbox-disabled-billing', 'inbound-network', 'outbound-network',
  'grain-debug-log', 'cold-activity',
];
const withoutTestGrain = ['collections-click', 'login-providers', 'dev-mounts'];

function needsTestGrain(name) {
  if (!name || withTestGrain.includes(name)) return true;
  if (withoutTestGrain.includes(name)) return false;
  throw new Error(`Unknown Rust recovery case: ${name}`);
}

module.exports = { needsTestGrain };

if (require.main === module) {
  if (process.argv.length === 2) console.log([...withTestGrain, ...withoutTestGrain].join('\n'));
  else needsTestGrain(process.argv[2]);
}
