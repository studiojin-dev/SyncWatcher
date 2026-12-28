# ADR-20261226-0043-PRX: Editor-ready proxy layout and folder reorganization
Status: Accepted
Date: 2026-12-26
Tags: sync-task, save-rules, camera, proxy, file-operations, safety, macos
TL;DR: Store proxies as `Video/Proxy/<original name>` through a new `{clip}` token, and add a previewed, move-only tool that converts existing folders recursively.

## Context

- The type-based camera presets (ADR-0037) wrote `Video/C0001.MP4` and `Proxy/C0001S03.MP4`. The proxy is neither beside its original nor named like it.
- The DaVinci Resolve 21.1 Reference Manual (chapter 8) says a proxy made elsewhere needs the same file name (excluding extension), timecode and frame rate as its source. Resolve writes its own proxies to a `Proxy` subfolder beside the original. The manual does not promise automatic linking of camera proxies, but a check in Resolve 21.2 on 2026-12-26 showed it: importing only the originals of three reorganized Sony a7 V clips attached the proxies in `Video/Proxy` without a manual link. Final Cut Pro and Premiere Pro were not checked.
- For Premiere Pro, an Adobe employee's 2016 forum answer asks for `<original>_Proxy` names. Final Cut Pro relinks proxies manually and matches by related file names and folder proximity. No single naming style is documented to work best in all three.
- `{name}` is the whole file stem, so no template could drop Sony's `S03`.
- In a real a7 V library, all 108 proxy/original pairs had identical header creation times.

An ADR is required for this decision.

## Decision

### Save rules

1. Add the `{clip}` token. For files classified as proxy it is the stem without Sony's `S0<digit>` suffix; for all other files it equals `{name}`.
2. In the presets `camera-by-type`, `camera-by-date-type` and `camera-dated-filenames`, the proxy rule uses the folder `Video/{category}` and `{clip}` in place of `{name}`. `camera-by-date` is unchanged because it keeps all types together.
   When an original receives a collision suffix (`_2`, or `_b` across sources), a proxy named with `{clip}` receives the same suffix in the same place, so it does not appear to belong to another card's clip. Its original is looked up in the same folder and, for a proxy in a `Proxy`, `Proxies` or `SUB` folder, in the parent folder and in the `CLIP` (Sony) or `VIDEO` (Panasonic P2) folder beside it. In `SUB`, only names with Sony's suffix are paired.
   Such a proxy also uses its original's date and time for date tokens, because the two files can be stamped a second or more apart, which would give them different names or date folders. A proxy without an original uses its own.
3. Stored templates are not migrated. A silent change would remap existing targets, copy proxies again and report the old ones as orphans. Users opt in by resetting the built-in templates or editing the rule.

### Reorganizing existing folders

4. A sidebar view scans one user-selected folder recursively and shows a plan. Nothing changes until the user confirms.
5. Only video files classified as proxies move, to `<original folder>/Proxy/<original name>[_Proxy].<ext>`. Originals never move. `.LRV`/`.LRF` files are ignored because editors may not accept the extension.
6. The original is searched in the proxy's own folder. Only when that folder is named `Proxy`, `Proxies` or `SUB` are its parent and sibling folders searched too, because cameras reuse clip numbers across days. In `SUB`, a name without Sony's suffix is not paired, because it can be an original from a second camera.
7. A proxy is skipped with a reason when the original is missing or ambiguous, when both headers have creation times that differ by more than 2 seconds, or when the destination exists.
8. `M4ROOT`, `XDROOT` and `DCIM` folders, Panasonic P2 `CONTENTS` folders (recognized by their `CLIP` and `VIDEO` subfolders), app packages, hidden items and symbolic links are not entered.
9. Applying scans again and runs only moves that are both in the new plan and in the confirmed list, so paths from the renderer are never executed directly. Folders on the path must be real directories (ADR-0030). Renames use `RENAME_EXCL`; on file systems without it, an existence check precedes the rename.
10. A proxy folder left empty, or holding only `.DS_Store`, is removed.
11. Moves are refused while any task operation is running. The feature is not exposed through MCP.

## Consequences

- New imports and existing folders can share one layout that meets Resolve's documented name rule.
- Users with stored presets must opt in. Until the save rule matches, the orphan scan of a reorganized Target lists the moved proxies as deletion candidates, and a sync can copy proxies to the old location again unless copy history (ADR-0040) skips them. The confirmation dialog and docs tell users to change the rule first. Mirrors of the folder copy the proxies again and keep the old copies as orphans.
- There is no undo. The original `S0n` suffix is not recorded.
- A sync that starts during a move is not blocked. The worst expected result is a failed or repeated copy.
- On file systems without `RENAME_EXCL`, another process could create the destination between the check and the rename.
- If a user renames the Video category, the literal `Video` in the proxy rule must be edited too.
- The Mac App Store build needs no new entitlement: the folder comes from the native open panel, covered by user-selected read-write access. The folder is used only in the current session, so no security-scoped bookmark is stored (ADR-0021). This has not yet been tested in a sandboxed build.

## Alternatives considered

- **Strip `S0n` from `{name}`:** rejected because it changes existing custom templates.
- **Migrate stored presets automatically:** rejected because it remaps existing libraries without consent.
- **Create links or copies instead of moving:** rejected because exFAT has no links and copies duplicate large files.
- **Reorganize during sync:** rejected because sync must not move files it did not plan to copy.
