# Checking Sandstorm with Lean

Lean defines the expected sharing permissions for private grains and how
those permissions change after each grant or revocation.
The Meteor shell checks its four permission APIs against these results.
Separate checks cover Powerbox matching, grain upgrades and restores, saved
references, grain deletion, release versions and job scheduling.

## Run

Use the Lean version in `lean-toolchain` (including Lake) and Node.js 22.17
or newer. The fast checks below run from this directory without npm packages,
Mathlib, Meteor or a database.

```sh
lake build
node compare.mjs
node check-build-number.mjs
node check-scheduler.mjs
node check-powerbox.mjs
node check-lifecycle.mjs
```

The build checks the proofs and the hand-written expectations in
[Examples.lean](Examples.lean). The second command computes the expected
results in Lean and checks the shell in Node with lightweight Meteor stubs.

For the full Meteor server suite, run the following from the repository root
with the usual Sandstorm build dependencies installed.

```sh
shell/test-packages.sh -l
```

The optional `-l` flag runs the Powerbox and lifecycle checks and generates
fresh permission and lifecycle cases for the Meteor tests. Combine
it with `-f` to skip the shell build when the shell environment is already
prepared. Without `-l`, ordinary Meteor tests have no Lean dependency.
The [server test](../shell/imports/server/lean-permissions.tests.js) runs
with Meteor's input checks and local `Mongo.Collection(null)` instances, as
in the existing permission tests. Look for the `Lean checked` summary.

A mismatch identifies the case, vertex and shell method. For a mismatch
after a change it also names the step and the operation applied. Replay
one case or export its inputs and expected results from this directory.

```sh
node compare.mjs --case history-duplicates
node compare.mjs --case history-duplicates --export .lake/example.json
```

Omit `--case` to export the entire suite. The JSON object has
`format: "sandstorm.permissions.v2"` and a `cases` array. Each entry has
a unique `id`, an initial `snapshot`, a list of `changes` and an `expected`
array. Table 0 describes the starting state. Table 1 follows the first
change, and so on. An empty change list has one table. The adapter also
accepts v1 files containing a single `expected` table per case.

Export only runs Lean. To replay an exported file in Meteor, set
`SANDSTORM_LEAN_PERMISSIONS` to its absolute path and run
`shell/test-packages.sh` without `-l` so the file is reused.

## Powerbox requests

[Powerbox.lean](Powerbox.lean) models the descriptor rules in
[powerbox.capnp](../src/sandstorm/powerbox.capnp). Adding a required tag
narrows a query. Adding an offered tag lets a provision satisfy more queries.
The two implications are proved separately in `covers_sound` and
`offers_sound`. The model also proves that reordering or duplicating
alternatives cannot change which quality wins for one provision.

[check-powerbox.mjs](check-powerbox.mjs) runs the shell publication with
in-memory providers. It compares 1,944 pairs of query alternatives and
1,944 pairs of provision alternatives. Try the “files except video” example
near the top of that file. The matching video exclusion wins even if the
general request appears last.

The generated cases use atomic tag values, wildcards and repeated IDs.
[Meteor tests](../shell/imports/server/powerbox-matching.tests.js) also
exercise packed Cap’n Proto descriptors and the native value matcher. When
ranking specificity the shell recognizes a whole-value wildcard and identical
encoded values. It treats different non-null encodings as incomparable, so
implication between arbitrary nested constraints is outside this check.

## Grain lifecycle

[GrainLifecycle.lean](GrainLifecycle.lean) models package selection. The
`direct_upgrade` theorem says a grain can switch to a different package of
the same app at any equal or higher version, even after skipping releases.
`no_downgrade` and `upgrade_once` check version ordering and repeated
upgrades. Apps determine how to migrate their own stored data. The shell
records the assigned package version in backups and leaves
`minUpgradableAppVersion` unenforced.

[check-lifecycle.mjs](check-lifecycle.mjs) checks backup and restore across
64 version pairs, including zero and the upper limit of UInt32. It uses
in-memory database and backend substitutes. The `-l` run checks the same
pairs against Meteor’s upgrade method, including retries. Regression tests
also check that shutdown completes before a package change and that a
concurrent change survives.

The Meteor suite checks 216 three-release histories for both saved references
and notification handles and overlaps up to three deletions in 12 cases.

`release_once`, `releases_commute` and `alive_after_release` reason about
which saved rows survive. App references are independent even when two
refer to the same object. Notifications are dismissed after the last saved
handle goes away. The model covers shell bookkeeping and successful effects.
It does not model arbitrary app-side object collection, crashes during a
database operation or every possible interleaving. `usage_preserved`
assumes that usage initially includes the grain’s size.

## Scheduled jobs

[Scheduler.lean](Scheduler.lean) models one poll for a due job. A stale
heartbeat counts as an interrupted attempt. The initial run can be followed
by up to five retries. Lean proves that each retry consumes budget, that
a one-shot finishes after a non-disconnection result, and that a stale job
with no remaining retries finishes without another callback.

[JobClaims.lean](JobClaims.lean) models concurrent polls for a single job.
Previously two polls could dispatch the same one-shot before its first
heartbeat. The scheduler now claims a ready job in a single conditional
MongoDB update. The update checks the observed period, run number and
heartbeat, increments the run number and sets a heartbeat immediately.
It renews the claim during callback restoration and checks it again before
dispatch. Retries and new periods keep the counter. Older records start at
zero without a migration.

- `claimed_not_ready` proves the row stays ineligible through the three-minute
  timeout boundary while the claimed state remains unchanged.
- `claim_once` proves that a second worker holding the same observation
  cannot win, even after intervening updates.
- `retired` and `late_write_ignored` prove that an attempt which has lost
  ownership cannot regain it or update the row on any later step.

[check-scheduler.mjs](check-scheduler.mjs) checks 112 single-poll cases
and 24 two-worker cases against Lean. It also exercises overlapping polls,
a worker suspended during restoration, a slow restore with heartbeats,
and a failed callback lookup followed by a healthy job. A failed lookup
leaves that job ready for a later poll. Other jobs can still run.
The tests check the period names in [grain.capnp](../src/sandstorm/grain.capnp)
and wait for callback saving and job insertion separately, including failures.

The fast check uses the shell scheduler and database methods with in-memory
rows, a fixed clock and simulated RPC and timers. The
[Meteor tests](../shell/imports/server/scheduled-job.tests.js) additionally
exercise the conditional writes against the test server's MongoDB. These
tests run with the ordinary Meteor suite.

The proofs assume atomic database updates and a unique job ID for the
lifetime of the row. The model cannot guarantee exactly-once app side
effects. For example, if a worker crashes after a callback acts but before
recording completion, another worker can retry it after timeout.

## Release version formatting

[BuildNumber.lean](BuildNumber.lean) proves that the build number assigned by
[release.sh](../release.sh) decodes to the original branch and minor version
for every minor version from 0 through 999.

[check-build-number.mjs](check-build-number.mjs) compares the shell UI and the
ACME package agent with versions produced by Lean. The regression case is build
313, which used to report `Sandstorm/v313.313` instead of `Sandstorm/v0.313`.
The test stubs the ACME client constructor and stops there. It makes no network
requests, creates no keys and writes no settings.

## Sharing permissions

The sharing model computes which accounts and links (webkeys) can open each
private grain and which app permissions they hold. A share can depend on an
account or webkey holding permissions on another grain through a
`permissionsHeld` requirement.

[Roles.lean](Roles.lean) resolves each share against its grain's roles. With
no explicit role, the first default role supplies the base permissions. If
there is no default, the base is empty. A numbered role uses its listed bits,
and `allAccess` selects every declared bit. Individual additions apply first,
then removals. Missing bits count as false.

[Permissions.lean](Permissions.lean) defines `Holds` by two rules. Each grain's
owner starts with access and every declared app permission. A live share
transmits a permission if the sharer holds it on that grain, the share allows
it, and all requirements are satisfied. Shares and requirements implicitly
include `canAccess`, even with an empty permission list.

For example, Alice offers Bob access to a document if Alice can open Bob's
calendar. Bob offers Alice access to the calendar if Bob can open the document.
Those two shares alone leave both waiting. An independent share of calendar
access to Alice can satisfy the first condition, then Bob's document access
satisfies the second.

[Webkeys.lean](Webkeys.lean) models a link as a distinct recipient. Each
link has a unique index in the original snapshot, even after revocation.
An account can receive multiple independent shares. A webkey gets its
permissions through the single token that created it.

The proofs apply to arbitrary finite snapshots in this model.

- `webkey_iff` characterizes when a webkey holds a permission.
  `Chain.inherited` proves that every ancestor of a webkey must hold each
  permission it receives. `Chain.revoked` proves that revoking any ancestor
  yields no access for every descendant webkey when recomputing the snapshot.
- `Chain.blocks_guard` shows that a share requiring access to such a link
  cannot satisfy all its requirements, even if it requires no app bits.
  Other shares to the same account can still contribute permissions.
- `resolve_iff` proves that a bit survives exactly when the role or additions
  supply it and the removals omit it. `direct_share_iff` proves the same
  formula for the recipient's output on a single unconditional share from
  the owner to a different account or to a webkey.
- `restrict_one` proves that adding exclusions to one share cannot create
  new permissions anywhere in the snapshot, including on dependent grains.
- `mem_guards` shows that expanding each requirement into individual facts
  preserves the grain and the subject of the requirement.
  `Holds.origin` ties every granted permission
  to the initial permissions of the owner of that same grain.
- `Holds.unseeded` rules out circular justifications, including those spanning
  grains. If no fact in a set is initial and every way to establish one needs
  a fact in that set, none can be derived.
- `Holds.outside` rules out a permission for a group excluding the owner
  when no incoming share carries that permission.
- `mem_liveShares` characterizes exactly which shares have an unrevoked token.
  `revoke_one` proves that marking one token revoked cannot add any fact to
  the recomputed result. Independent shares can preserve access.
- `evaluate_iff` proves that the terminating evaluator derives exactly the facts
  justified by the rules. `access_iff` and `bit_iff` connect those facts to
  the presence of a result and each declared bit in the returned vector.
- [Snapshot.lean](Snapshot.lean) defines the result table. `account_column`,
  `mem_webkeys` and `webkey_column` describe which principals appear on
  each grain. `cell_spec` proves that every declared query has an answer,
  its access and app bits agree with `Holds`, and every returned vector
  has exactly the declared width.

## Grants and revocations over time

[Changes.lean](Changes.lean) specifies two operations on a snapshot. A grant
appends a live share. A revocation sets the selected share's `revoked` flag
and keeps its index. The model rejects unknown indices. Each case uses one
pair of Meteor collections. The test inserts or updates a document, waits
for the write, then queries every account and webkey again.

- `history_length` counts the starting state and every subsequent step.
  `history_column` proves that each original column refers to the same
  principal throughout the sequence, even as new links are appended.
- `grant_preserves` and `revoke_subset` prove that a grant cannot remove
  facts and a revocation cannot add them. `revoke_idempotent` and
  `revoke_commutes` show that repetition and order leave the final state
  unchanged for the same set of revocations. Intermediate answers may differ.
- `revoke_duplicate` proves that revoking one of two identical shares leaves
  all permissions intact. `revoke_grant_restores` proves that granting a
  share and immediately revoking it restores all previous answers, including
  on dependent grains. A newly added webkey keeps its own column.

The `history-membrane` and `history-merged-roles` cases replay cross-grain
requirements from Meteor's permission tests. In `history-duplicates`, Carol
receives two identical shares of a prerequisite. Revoking the first twice
leaves her second share intact. Only the final revocation withdraws the
dependent grant. Two more cases exercise opposite revocation orders on a
grain with no app permissions.

To run a sequence directly, pass an array of scenarios to Lean. Each grant
uses the same fields as a share in the initial snapshot and must have
`revoked` set to `false`. A revocation names a zero-based share index.

```sh
echo '[{
  "snapshot": {
    "grains": [{"owner": 0, "permissionCount": 2}],
    "accountCount": 2, "shares": []
  },
  "changes": [
    {"grant": {"grain": 0, "sharer": 0, "recipient": 1, "permissions": [true, false],
               "requirements": [], "revoked": false}},
    {"revoke": 0}
  ]
}]' | lake exe permissions --history
```

For account 1 the three answers are `null`, `[true,false]` and `null`. The
full output is indexed by scenario, step, grain and principal column.

## What the comparison tests

[cases.mjs](cases.mjs) defines inputs and stable names. [compare.mjs](compare.mjs)
obtains all expected results from Lean. The [test adapter](../shell/imports/server/lean-permissions.js)
loads each initial snapshot into fresh local collections and calls the shell's
[permissions.js](../shell/imports/sandstorm-permissions/permissions.js).
For each account and webkey it compares `mayOpenGrain` and
`mayOpenGrainAsync` with the presence of a Lean result. It also checks
`grainPermissions` and `grainPermissionsAsync` against the full result,
including every bit. Both implementations receive revoked tokens and
independently select live shares and resolve role assignments.

The fast Node check uses the same adapter with [shell-fixture.mjs](shell-fixture.mjs)
standing in for Meteor modules and implementing the selectors and updates used here.

The comparison covers all 625 assignments of absent, access only, read,
write, or both to four edges (owner to each of two recipients, and each
recipient to the other). Additional cases exercise default and numbered roles,
permission adjustments, merging roles, revocation, grains with no app
permissions, parent links, webkey requirements, and cross-grain examples
adapted from [the shell's permission tests](../shell/imports/sandstorm-permissions/permissions.tests.js).

This is a finite comparison with JavaScript. The proofs cover the Lean model,
state transitions, evaluator and result table. JSON encoding and decoding, the test adapter,
the JavaScript implementation and the database are outside the proof.
The model uses synthetic identifiers for private grains, accounts, and
webkeys. It omits bearer strings, issuing or expiring tokens, public grains,
admin and `tokenValid` requirements, and invalidation of existing sessions.
All reads follow completed writes. The suite assumes sequential updates.

## Run a snapshot directly

`lake exe permissions` reads an array of snapshots from standard input.
Grains and accounts use zero-based indices. Each share includes a `revoked`
boolean. The output is indexed by snapshot, then grain. Each row lists
accounts in numeric order followed by webkeys for that grain in share order,
including revoked links. A result of `null` means no access. An empty array
still allows opening the grain. Account-only snapshots keep their output shape.

Role assignments use the field names in `permissions.js`. A grain may list
`roles`. A share's `roleAssignment` selects one of `{"none": null}`,
`{"roleId": 0}` or `{"allAccess": null}` and may include `addPermissionSet`
and `removePermissionSet`. The older share field `permissions` is shorthand
for additions to the default role. Inside a requirement, `permissions` lists
the required bits directly.

In this example the default role grants the first bit. The share adds the
second bit and removes the first. The recipient also meets the access
requirement by owning grain 1.

```sh
echo '[{
  "grains": [
    {"owner": 0, "permissionCount": 2,
     "roles": [{"permissions": [true, false], "default": true}]},
    {"owner": 1, "permissionCount": 0}
  ],
  "accountCount": 2,
  "shares": [{
    "grain": 0, "sharer": 0, "recipient": 1, "revoked": false,
    "roleAssignment": {
      "none": null, "addPermissionSet": [false, true], "removePermissionSet": [true]
    },
    "requirements": [{"grain": 1, "account": 1, "permissions": []}]
  }]
}]' | lake exe permissions
```

The expected output is `[[[[true,true],[false,true]],[null,[]]]]`.

## Model a parent link

A numeric `sharer` or `recipient` denotes an account. A webkey recipient
uses `{"webkey": i}` where `i` is the zero-based position of the token in
the full `shares` array. Use that object as a later share's `sharer` to
model a parent link. A requirement can likewise name `"webkey": i` in
place of `"account": i`.

Here the parent has both bits and the child receives only the second.

```sh
echo '[{
  "grains": [{"owner": 0, "permissionCount": 2}],
  "accountCount": 1,
  "shares": [
    {"grain": 0, "sharer": 0, "recipient": {"webkey": 0}, "revoked": false,
     "roleAssignment": {"allAccess": null}, "requirements": []},
    {"grain": 0, "sharer": {"webkey": 0}, "recipient": {"webkey": 1}, "revoked": false,
     "permissions": [false, true], "requirements": []}
  ]
}]' | lake exe permissions
```

The result is `[[[[true,true],[true,true],[false,true]]]]`. Setting the
first share's `revoked` field to `true` gives `[[[[true,true],null,null]]]`.
