// Inputs only. The expected answer for every case comes from Lean.
export const cases = [];

function add(id, snapshot, changes = []) {
  cases.push({ id, snapshot, changes });
}

const open = [false, false];
const read = [true, false];
const write = [false, true];
const both = [true, true];

function share(sharer, recipient, permissions, requirements = [], grain = 0) {
  return { grain, sharer, recipient, permissions, requirements, revoked: false };
}

function graph(id, shares) {
  add(id, { grains: [{ owner: 0, permissionCount: 2 }], accountCount: 3, shares });
}

function graphs() {
  // Every assignment of absent, access only, read, write, or both to four directed edges.
  const choices = [null, open, read, write, both];
  const names = ["absent", "open", "read", "write", "both"];
  for (const a of choices) {
    for (const b of choices) {
      for (const c of choices) {
        for (const d of choices) {
          const id = [a, b, c, d].map(bits => names[choices.indexOf(bits)]).join("-");
          graph("edges-" + id, [share(0, 1, a), share(0, 2, b), share(1, 2, c), share(2, 1, d)]
              .filter(s => s.permissions));
        }
      }
    }
  }

  // Parallel shares and a cycle, before and after revoking the only source of write.
  for (const revoked of [false, true]) {
    graph(revoked ? "parallel-revoked" : "parallel", [
      share(0, 1, read), { ...share(0, 1, write), revoked },
      share(1, 2, both), share(2, 1, both),
    ]);
  }

  // Two mutually dependent shares, with and without an independent seed.
  const cycle = [share(0, 1, read, [{ grain: 0, account: 2, permissions: write }]),
                 share(0, 2, write, [{ grain: 0, account: 1, permissions: read }])];
  graph("cycle", cycle);
  graph("cycle-seeded", [...cycle, share(0, 1, read)]);

  // Even an empty permissionsHeld set requires access. All requirements must hold.
  for (const [name, permissions] of [["open", []], ["read", read], ["both", both]]) {
    const guarded = share(0, 2, both, [
      { grain: 0, account: 1, permissions },
      { grain: 0, account: 0, permissions: write },
    ]);
    graph("requires-" + name, [guarded]);
    graph("requires-" + name + "-with-read", [guarded, share(0, 1, read)]);
  }
}

graphs();

// With no app-defined permissions, [] and null must still be distinct.
add("no-app-bits", {
  grains: [{ owner: 2, permissionCount: 0 }], accountCount: 3, shares: [share(2, 1, [])],
});

// Revoking a requirement should withdraw access downstream even though the
// direct shares on the path from the owner to the recipient are unchanged.
for (const revoked of [false, true]) {
  add(revoked ? "downstream-revoked" : "downstream", {
    grains: [{ owner: 0, permissionCount: 2 }], accountCount: 5,
    shares: [
      share(3, 4, both),
      share(0, 3, both, [{ grain: 0, account: 2, permissions: read }]),
      share(1, 2, both),
      { ...share(0, 1, read), revoked },
    ],
  });
}

// The account-to-account loop from "membrane requirements loop" in permissions.tests.js.
const grains = [{ owner: 0, permissionCount: 2 }, { owner: 1, permissionCount: 1 }];
add("cross-grain-cycle", {
  grains, accountCount: 2,
  shares: [
    share(0, 1, both, [{ grain: 1, account: 0, permissions: [] }]),
    share(1, 0, [true], [{ grain: 0, account: 1, permissions: [] }], 1),
  ],
});

// Account version of "membrane requirements" before grant, after grant and after revocation.
const guarded = share(0, 2, write, [{ grain: 1, account: 2, permissions: [true] }]);
const grant = share(1, 2, [true], [], 1);
for (const [id, shares] of [
  ["cross-grain", [guarded]],
  ["cross-grain-granted", [guarded, grant]],
  ["cross-grain-revoked", [guarded, { ...grant, revoked: true }]],
]) {
  add(id, { grains, accountCount: 3, shares });
}

// Account versions of the default role and merged roles in permissions.tests.js.
const document = {
  owner: 0, permissionCount: 3,
  roles: [
    { permissions: [true, true, true] },
    { permissions: [true, false, false], default: true },
    { permissions: [false, false, true] },
    { permissions: [false, false, false] },
  ],
};

function assigned(roleAssignment, sharer = 0, recipient = 1) {
  return { grain: 0, sharer, recipient, roleAssignment, requirements: [], revoked: false };
}

for (const [id, shares] of [
  ["default", [assigned({ none: null })]],
  ["all", [assigned({ allAccess: null })]],
  ...document.roles.map((_, roleId) => ["role-" + roleId, [assigned({ roleId })]]),
  ["merged", [assigned({ roleId: 1 }), assigned({ roleId: 2 })]],
  ["reshared", [assigned({ none: null }), assigned({ allAccess: null }, 1, 2)]],
  ["adjusted", [assigned({ none: null, addPermissionSet: [false, true], removePermissionSet: [true] })]],
  ["removed", [assigned({ roleId: 2, addPermissionSet: [true], removePermissionSet: [true] })]],
]) {
  add(id, { grains: [document], accountCount: 3, shares });
}

// Mirror "default role", "parentToken", "merge user permissions" and
// "permissionsHeld with tokenId" in the shell's permissions.tests.js.
const parent = assigned({ allAccess: null }, 0, { webkey: 0 });
const child = assigned({ roleId: 2 }, { webkey: 0 }, { webkey: 1 });
const conditional = {
  ...assigned({ allAccess: null }),
  requirements: [{ grain: 0, webkey: 0, permissions: [] }],
};
for (const [id, shares] of [
  ["webkey-default", [assigned({ none: null }, 0, { webkey: 0 })]],
  ["webkey-child", [parent, child]],
  ["webkey-parent-revoked", [{ ...parent, revoked: true }, child]],
  ["webkey-merged", [
    parent, assigned({ roleId: 1 }, { webkey: 0 }, 1),
    assigned({ allAccess: null }, 0, { webkey: 2 }), assigned({ roleId: 2 }, { webkey: 2 }, 1),
  ]],
  ["webkey-required", [parent, conditional]],
  ["webkey-required-revoked", [{ ...parent, revoked: true }, conditional]],
]) {
  add(id, { grains: [document], accountCount: 2, shares });
}

// A link's token index and its position in the row differ across grains.
// This also exercises the column order checked independently in Examples.lean.
add("webkey-interleaved", {
  grains, accountCount: 2,
  shares: [
    { ...parent, revoked: true },
    share(1, { webkey: 1 }, [], [], 1),
    assigned({ allAccess: null }, 0, { webkey: 2 }),
  ],
});

// Reproduce the two "membrane requirements" timelines from Meteor's tests.
// Every update is applied to the same collections within a case.
const linkedGrains = [document, { ...document, owner: 1 }];
const prerequisite = { grain: 1, account: 2, permissions: [true, false, false] };
const dependentLink = { ...parent, requirements: [prerequisite] };
const firstRole = { ...assigned({ roleId: 1 }, 1, 2), grain: 1 };
const lastRole = { ...assigned({ roleId: 2 }, 1, 2), grain: 1 };

add("history-membrane", {
  grains: linkedGrains, accountCount: 3, shares: [dependentLink],
}, [
  { grant: firstRole },
  { revoke: 1 },
  { grant: { ...firstRole, requirements: [{ ...prerequisite, account: 0 }] } },
  { grant: { ...firstRole, recipient: 0 } },
]);

add("history-merged-roles", {
  grains: linkedGrains, accountCount: 3, shares: [dependentLink],
}, [
  { grant: { ...child, roleAssignment: { allAccess: null },
    requirements: [{ ...prerequisite, permissions: [true, false, true] }] } },
  { grant: firstRole },
  { grant: lastRole },
  { revoke: 3 },
]);

// These equal shares have independent identities. Revoking an index twice
// must leave the other copy usable. Mirror the sequence in Examples.lean.
add("history-duplicates", { grains, accountCount: 3, shares: [guarded] }, [
  { grant }, { grant }, { revoke: 1 }, { revoke: 1 }, { revoke: 2 },
]);

// The same final grant set in either revocation order. Include the zero-bit
// grain to distinguish an empty permission vector from no access.
for (const [first, second] of [[0, 1], [1, 0]]) {
  add("history-order-" + first + "-" + second, {
    grains: [{ owner: 0, permissionCount: 0 }], accountCount: 3, shares: [],
  }, [
    { grant: share(0, 1, []) }, { grant: share(0, 2, []) },
    { revoke: first }, { revoke: second },
  ]);
}
