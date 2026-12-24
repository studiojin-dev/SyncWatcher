# ADR-20261223-0042-OLK: Orphan cleanup deletes the link, not what it points to
Status: Accepted
Date: 2026-12-23
Tags: sync-engine, orphan-cleanup, symlink, path-validation, safety, macos
TL;DR: Orphan cleanup never resolves symbolic links. A selected link is removed as a link, a path that passes through a link is skipped, and the target root itself is never a delete candidate.

## Context

- ADR-20260211-0003 replaced automatic target-side deletion with an explicit orphan scan and a confirmed manual cleanup.
- The scan does not follow symbolic links, so a link inside the target is listed as one orphan entry.
- The cleanup resolved every selected path with `canonicalize` before deleting it. The check that the resolved path stays inside the target passed for any link that points back into the target, and the delete then ran on the resolved path:
  - a link to an in-sync file deleted that file and left the link;
  - a link to an in-sync folder ran a recursive delete on the real folder;
  - a link to the target root ran a recursive delete on the whole target.
- An empty relative path or `.` resolved to the target root in the same way.
- A link whose destination no longer exists failed the existence check and could never be cleaned up.
- The scan reported every entry that is not a regular file as a folder, so the cleanup window showed links with a folder icon.
- Deletion here is permanent (it does not go through the Trash), so what is removed must match what the user selected.
- ADR-20260627-0030 already rejects symlink components before writes into the target. Cleanup did not follow the same rule.

## Decision

1. Orphan cleanup does not resolve symbolic links in the selected path. The delete path is rebuilt from the canonical target root one component at a time.
2. A path is skipped when any component before the last one is not a real directory. This covers links to folders inside and outside the target. A component that cannot be inspected (for example, no permission) is skipped the same way and is not reported as a failure.
3. The last component is inspected without following links:
   - a symbolic link is removed as a link, and is counted as one file;
   - a real directory is removed recursively (the recursive delete does not follow links inside it);
   - a missing entry is skipped.
4. A path with no name component (empty, `.`) is skipped. The target root is never deleted by cleanup.
5. A dangling link can be deleted.
6. The scan marks an entry as a folder only when it is a real directory. Links are listed as files with size 0.

## Consequences

- Positive
  - Deleting a link in the cleanup window removes only that link. In-sync files, real folders and the target root are no longer reachable through a link.
  - Dangling links can be cleaned up from the app.
  - Cleanup follows the same no-follow rule as ADR-20260627-0030.
- Trade-offs
  - A path given through a linked folder (for example `link/file`) is skipped instead of deleted. The scan never produces such a path; only a caller that passes paths by hand is affected.
  - Deletion is still permanent. Moving entries to the Trash was not part of this decision.
  - The check and the delete are separate filesystem calls, so a process that swaps a folder for a link between them can still redirect the delete. An `openat`-based delete would close that window (deferred, as in ADR-20260627-0030).

## Alternatives Considered

1. Leave symbolic links out of orphan cleanup entirely
   - Rejected: it protects data, but links, including dangling ones, could never be removed from the app.
2. Refuse only links that resolve to the target root or to an ancestor of the link
   - Rejected: it stops the whole-target delete but still deletes the file or folder that any other link points to.
3. Keep resolving links and warn in the confirmation window
   - Rejected: the user selected the link, and a warning does not make the deleted item match the selection.
