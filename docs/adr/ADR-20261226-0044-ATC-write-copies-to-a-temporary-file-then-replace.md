# ADR-20261226-0044-ATC: Write copies to a temporary file, then replace the target
Status: Accepted
Date: 2026-12-26
Tags: sync-engine, conflict-review, copy, cancellation, safety, macos
TL;DR: Every copy into a target is written to a temporary file in the same folder and renamed to its final name only when it is complete, so a cancelled or failed copy leaves the previous target file untouched and no partial file under the final name.

## Context

- Sync copies and conflict-review copies opened the final target path with `truncate` and wrote in place.
- Cancelling a sync drops the copy future, so the copy can stop at any point. An overwrite destroyed the previous good copy as soon as it started.
- The partial file kept the time of the interruption as its modified time. The next run usually saw it as a target-newer conflict (ADR-20260219-0005) and did not copy it again. `sync-cli` printed `Nothing to synchronize!`.
- When verification after the copy failed, the target was deleted, although the previous good copy had already been overwritten.
- A read-only source file made its target read-only, so the next in-place update failed with `Permission denied`.

## Decision

1. Sync copies and conflict-review copies share one writer. It creates `.syncwatcher-partial-<random>` in the target's own folder, writes and optionally verifies it, sets permissions and modified time, and then renames it to the final name.
2. Nothing touches the existing target file before the rename. On error, failed verification or cancellation, only the temporary file is removed.
3. The symlink check of ADR-20260627-0030 runs again right before the rename. A target path that exists but is not a regular file, or is a locked file, is refused before copying.
4. When an existing file is replaced, the new content is flushed to disk before the rename, and extended attributes (for example Finder tags) are copied from the old file on a best-effort basis. A flush error stops the replacement; only an unsupported full flush falls back to a plain `fsync`. New files are not flushed one by one, because there is no previous copy to lose.
5. The modified time and permissions come from the opened source before reading. A source that changes during the copy looks newer in the next comparison.
6. While a file is being copied, its temporary file is readable only by the user when permissions will be set afterwards, so private content is not exposed under wider default permissions.
7. If the content is complete but permissions or modified time cannot be set, the file is still put in place. A sync copy reports the error, as before. When setting permissions fails, the file can stay readable only by the user.
8. A crash, forced quit or unplugged volume can leave a temporary file behind.
   - Source scans skip these names, so a chained task does not copy them.
   - Target scans do not skip them, so they are listed in orphan cleanup unless the task's exclude patterns match them.
   - The app does not delete them on its own. The only automatic deletion is of the temporary file that the running copy created itself; ADR-20260211-0003 still applies to everything else.

## Consequences

- Positive
  - A cancelled or failed copy no longer damages an existing backup, and the next run copies the file again.
  - Read-only files can be updated by later syncs.
- Trade-offs
  - Overwriting needs free space for the old and the new file at the same time. When the volume is too full, the copy fails and the old file stays.
  - Overwriting needs permission to create files in the target folder, not only write permission on the file.
  - The replaced file is a new file: its creation date, owner and group, explicit ACL entries, file flags such as Finder's hidden flag, and hard links to the old file are not kept.
  - On volumes without native extended attributes (such as exFAT), macOS moves or removes the `._name` companion together with the rename. If `._*` files are themselves backed up, replacing `name` can rewrite or remove the target's `._name`; it may then show as a conflict or be copied again on the next sync. Excluding `._*` avoids this.
  - Overwriting is slower because of the flush, mostly with many small modified files.
  - New files are not flushed, as before. If power is lost or the volume is unplugged shortly after a copy finishes, a new file can be incomplete although its size and modified time look right. Verification after copy does not rule this out, because it can read from the system cache.
  - What happens when power is lost during the rename itself depends on the target file system. This decision does not claim more than the file system guarantees.
  - Partial files left by version 2.2.6 or earlier are not detected. They stay visible as conflicts, or can be found with checksum mode.

## Alternatives Considered

1. Keep writing in place and delete the target when a copy is interrupted
   - Rejected: the previous good copy is already gone at that point, and a crash skips the cleanup.
2. Derive the temporary name from the target file name
   - Rejected: long names would exceed the file name limit, and two copies of the same file could publish each other's partial content.
3. Delete leftover temporary files at the start of the next sync
   - Rejected: it would delete target files by name pattern without confirmation, which ADR-20260211-0003 removed.
4. Keep temporary files in a separate folder
   - Rejected: a rename works only within one volume, and a folder at the target root would show up in the user's backup.
