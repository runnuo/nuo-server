# Inspect and compact session storage

A session's journal holds the durable dialogue, usage, commands and workspace
effects. SQLite indexes these records for queries. Keep the journal together
with the catalog, content-addressed blobs and the rest of the instance.
Deleting individual segments can lose history even when the thread list
still looks complete.

## Inspect a running or stopped instance

Use the same environment as the daemon. On Linux the default data directory
is `~/.local/share/nuo-server`. With an explicit `NUO_HOME` it is
`$NUO_HOME/nuo-server/data`.

```sh
nuo-server storage status
```

This command only reads file metadata. It reports the presence of the live
journal, segment count, logical bytes in segments, checkpoints and auxiliary
files, and separate totals for published journal backups. Measurements can
change while the server writes. Hard links and filesystem block sharing mean
that logical sizes cannot predict free space after cleanup.

If `present` is false and this instance previously had sessions, stop the
daemon and verify the data path before continuing. Recover an accidentally
moved journal to its original location while the daemon is stopped. Keep
any newly created tree separate. Never overlay two journal generations.

## Upgrade and compact an existing store

Before upgrading, preserve an independent copy of the stopped instance.
The daemon and the offline command migrate the catalog to version 15 to
exclude older writers. To downgrade, restore the complete pre-upgrade copy.
Replacing only the catalog can expose new checkpoints to an incompatible
writer.

The daemon runs background maintenance after readiness for large or
multi-segment journals. Appends schedule a checkpoint at 512 frames or
64 MiB of pending records. A maintenance pass after each 24 hours of
continuous operation includes smaller tails before rolling backups.

For immediate cleanup, stop the daemon and any automatic restart service.
Run the new binary against the selected instance.

```sh
nuo-server storage status
nuo-server storage compact
nuo-server storage status
```

The offline command takes the writer lock, verifies the recoverable prefix
and processes one session at a time. Allow space for a new checkpoint and
any catalog migration backup. Old sessions may take time to read. The
JSON result includes before and after sizes and counts of compacted and
failed sessions. A nonzero exit with failed sessions means partial success.
Keep the inputs, check stderr for the affected session and fix the underlying
storage issue before retrying. Repeating the command skips unchanged
checkpoints. Restart the daemon and verify important threads.

Compaction retains the current history. It cannot reclaim bytes still
referenced by other generations. To permanently retire entire threads, see
[Manage threads and sessions](manage-threads.md).

## Backup scope

The daemon retains seven published journal trees under `nuo.backups/`.
New generations share identical files with other isolated backups when the
filesystem supports hard links. Old generations age out after successful
publication. Offline compaction leaves the backup history alone.

Journal snapshots do not contain external blobs. For recovery use a matching
copy of all instance data. Restore files by copying into a fresh directory,
without hard links to a backup generation. A backup on the same disk cannot
protect against loss of that disk.
