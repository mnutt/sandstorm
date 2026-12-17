# Local grain snapshots

The backend invokes the main Sandstorm executable as `snapshot`, using a
typed Cap’n Proto request on stdin and a result on stdout. Ekam builds the
worker and its tests with the rest of Sandstorm. The Makefile downloads and
verifies a pinned SQLite source archive for static linking.

Grain owners can use **Snapshots** in the legacy grain toolbar. Save pending
edits first. Capture stops the grain for everyone and the requesting tab
reloads afterwards. A snapshot includes the persistent sandbox tree only.
Capture is on demand and automatic before a restore. To save a version
before upgrading an app, capture it manually.

Each grain numbers snapshots from 1 in creation order. Deleting snapshots
leaves gaps, and numbers are never reused. The live grain has no version
number. On-demand snapshots have the title **Manual**. Safety snapshots
identify the version being restored.

When you create a snapshot, its title is selected for editing. Type a title
and click away or press Enter to save it. To rename an entry later, hover
over its row and choose the pencil. Escape cancels the edit. Renaming a
snapshot keeps its version number.

The copy icon (**Open as copy**) creates a private grain under the source
grain's current package. The copy retains identity records so the app can
recognize a collaborator if the owner shares it again. External capabilities,
sharing grants, scheduled jobs and linked grains remain separate. The trash
icon deletes a snapshot after confirmation.

**Restore** replaces the existing grain's sandbox. After confirmation,
Sandstorm stops the grain and saves its current state under the next version
number. For example, restoring version 2 when the latest snapshot is version 5
creates version 6 titled **Before restoring version 2**. Sandstorm verifies
the requested data in a staging directory and commits the safety snapshot
before atomically exchanging the two directories with Linux RENAME_EXCHANGE.
The grain ID, URL, history, current app version and current sharing settings
stay in place. To undo the change, choose **Restore** on the version shown in
the success message (version 6 in this example).

Both restore and copy check that the snapshot's app version is between the
active package's minimum upgradable version and its current version. If the
connection drops during restore, reopen the history to check the result.
The shell does not automatically replay an interrupted request.

Current collaborators can see historical data. Restoring does not undo
revocations, scheduled work or external effects. App-level references may
be missing, or refer to different objects after a rollback. Keep independent
backups. Permanent grain deletion removes its snapshot history too.

## Storage and limits

The backend runs one worker per operation and keeps the SQLite store beside
the sandbox at `var/sandstorm/grains/<id>/snapshots.sqlite`. Each capture
walks the whole tree, records a manifest, and stores new 64 KiB chunks
compressed with zlib and addressed by SHA-256. A shared lock on the grain
directory excludes capture while a supervisor is running. Capture holds the
exclusive lock, and the backend queues starts until it finishes.

The size beside a snapshot counts compressed bytes added to the chunk store
by that capture. A repeated chunk is counted once, even if used many times.
The figure excludes SQLite overhead and stays fixed after deletions, so it
does not predict how much space deleting an entry will reclaim.

The database page limit is 1 GiB per grain. There is no snapshot count limit.
Deletion reclaims unreferenced chunks. An interrupted transaction rolls back
when SQLite next opens the database. The page limit excludes SQLite journals
and restored copies. An in-place restore requires room for one more snapshot
and a fully materialized staging tree. If the exchange is unsupported, the
original sandbox remains live and the safety snapshot may already be saved.
Administrators still need to monitor server free space.

Copies and staged restores need space for all nonzero blocks. The worker
checks available space first and preserves zero blocks as holes. It verifies
the file manifest and chunk contents before publishing a restored tree.
Capture scans the tree even if only one file changed. The worker reports
allocated disk usage after commit. Snapshot jobs and ordinary backups are
serialized per grain while other grains can continue to run.

Regular files, directories, symlinks, hard links, rwx bits and modification
times below the sandbox root are preserved. Unix sockets are skipped. Other
special files fail capture. Ownership, extended attributes and the exact
boundaries of sparse extents are not preserved. The store is local to this
server and uses schema version 3.
Earlier prototype formats are unsupported.

## Tests

Run `make test-snapshots` for native worker tests, `shell/test-packages.sh -f`
after building for the Meteor tests, and `TESTCASE=tests/grain-snapshots.js make test`
for the legacy browser workflow.
