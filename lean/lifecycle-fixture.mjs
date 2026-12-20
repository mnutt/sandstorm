// Synthetic package, grain, and callback state. No network or external database.
export const methods = {};
export const Meteor = {
  startup() {}, publish() {},
  methods(map) { Object.assign(methods, map); },
  users: {
    async findOneAsync(id) { return { _id: id }; },
    find() { return { async fetchAsync() { return []; } }; },
  },
  Error: class extends Error {
    constructor(code, reason) { super(reason); this.error = code; }
  },
};
export const SandstormDb = { periodicCleanup() {}, generateIdentityId() { return "identity"; } };
export const globalDb = {
  isAccountSignedUpOrDemoAsync: async () => true,
  isUserOverQuotaAsync: async () => false,
};
export const Random = { id: () => "grain" };
export const Router = { map() {} };
export const Match = {};
export function check() {}
export const EJSON = {};
export function send() {}
export const SandstormPermissions = {};
export const inMeteor = fn => fn();
export default {};
