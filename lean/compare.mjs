import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { text } from "node:stream/consumers";
import { writeFileSync } from "node:fs";
import { registerHooks } from "node:module";
import { parseArgs } from "node:util";
import { cases } from "./cases.mjs";

async function generateSuite(selected) {
  const scenarios = selected.map(({ snapshot, changes }) => ({ snapshot, changes }));
  const lean = spawn("lake", ["exe", "permissions", "--history"], {
    cwd: import.meta.dirname,
    stdio: ["pipe", "pipe", "inherit"],
  });
  lean.stdin.end(JSON.stringify(scenarios));
  const [[status], output] = await Promise.all([once(lean, "close"), text(lean.stdout)]);
  assert.equal(status, 0, "Lean evaluator failed");
  const expected = JSON.parse(output);
  assert.ok(Array.isArray(expected));
  assert.equal(expected.length, selected.length);
  return {
    format: "sandstorm.permissions.v2",
    cases: selected.map((c, i) => {
      assert.equal(expected[i].length, c.changes.length + 1, c.id + " history length");
      return { ...c, expected: expected[i] };
    }),
  };
}

async function loadAdapter() {
  // Load the same test adapter and permissions.js that Meteor runs.
  const imports = new Set(["meteor/meteor", "meteor/check", "meteor/random", "meteor/mongo",
    "/imports/shared/collection-utils", "/imports/sandstorm-db/db"]);
  const fixture = new URL("./shell-fixture.mjs", import.meta.url);
  const adapter = new URL("../shell/imports/server/lean-permissions.js", import.meta.url);
  const permissions = "/imports/sandstorm-permissions/permissions";
  const hooks = registerHooks({
    resolve(name, context, next) {
      if (imports.has(name)) return { url: fixture.href, shortCircuit: true };
      if (name === permissions || name === adapter.href) {
        const url = name === permissions ? new URL("../shell" + name + ".js", import.meta.url) : adapter;
        return { url: url.href, format: "module", shortCircuit: true };
      }
      return next(name, context);
    },
  });
  try {
    return await import(adapter);
  } finally {
    hooks.deregister();
  }
}

const { values } = parseArgs({ options: { case: { type: "string" }, export: { type: "string" } } });
assert.equal(new Set(cases.map(c => c.id)).size, cases.length, "duplicate permission case id");
const selected = values.case === undefined ? cases : cases.filter(c => c.id === values.case);
if (!selected.length) throw new Error("Unknown permission case: " + values.case);
const suite = await generateSuite(selected);
if (values.export !== undefined) {
  writeFileSync(values.export, JSON.stringify(suite) + "\n");
  console.log(`Exported ${suite.cases.length} Lean cases to ${values.export}.`);
} else {
  const { checkPermissionSuite } = await loadAdapter();
  const { accounts, webkeys, changes } = await checkPermissionSuite(suite);
  console.log(`Matched all four permission APIs for ${accounts} account and ${webkeys} webkey queries ` +
      `in ${suite.cases.length} cases with ${changes} changes.`);
}
