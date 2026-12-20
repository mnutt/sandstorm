// Load the Meteor publication with deterministic in-memory providers. Tags here
// are atomic values. Meteor tests separately exercise Cap'n Proto encoding.
export const publications = {};
export const Meteor = {
  methods() {},
  publish(name, handler) { publications[name] = handler; },
};
export const SandstormPermissions = {};
export const check = () => {};
export const unique = values => [...new Set(values)];
export default {
  importSystem() { return {}; },
  parse(type, bytes) { return JSON.parse(bytes.toString()); },
  matchPowerboxQuery(query, value) { return query === value; },
};
