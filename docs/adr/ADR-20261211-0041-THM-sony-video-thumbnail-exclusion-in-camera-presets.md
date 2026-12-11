# ADR-20261211-0041-THM: Sony video thumbnail exclusion in camera presets
Status: Accepted
Date: 2026-12-11
Tags: sync-task, save-rules, camera, sync-engine, dry-run
TL;DR: Skip Sony M4ROOT/THMBNL JPEG thumbnails in the four built-in camera save presets, before target planning, while preserving photos, mirroring and custom templates.

## Context

- ADR-0037 classifies JPEG files as photos by extension. Sony stores video preview JPEGs such as `PRIVATE/M4ROOT/THMBNL/C0001T01.JPG`, which therefore enter `Photo` alongside actual captured stills.
- `Photo` is intended for captured still images; `Proxy` is intended for lower-resolution video clips. Neither is a suitable default destination for these preview images.
- Sony's [official Mac transfer guide](https://www.sony.com/electronics/support/articles/00015661) describes selecting and copying XAVC S 4K MP4 clips from `PRIVATE/M4ROOT/CLIP`, without requiring a THMBNL copy. This supports omitting previews for ordinary media imports; it does not establish that every Sony-specific application or card-restoration workflow can omit them.
- Sony's [HXR-NX200 operating guide, page 108](https://pro.sony/support/res/manuals/4745/9d0b741fbd07fc47a577289836176477/47458181M.pdf#page=108) shows THMBNL beside CLIP inside M4ROOT and warns against changing files/folders on the camera from a computer. The requested behavior concerns which files are copied, not deleting files from the source card.

An ADR is required for this decision.

## Decision

1. Apply a source-file exclusion only to the four existing camera preset IDs: `camera-by-type`, `camera-by-date-type`, `camera-by-date`, and `camera-dated-filenames`. Editing a preset's display name or target rules does not remove this policy. A custom template with its own ID retains its existing behavior. No serialized config fields, category values, dependencies or services are added.
2. Identify Sony preview images by the adjacent parent directories `M4ROOT/THMBNL` and a JPEG extension (`jpg`, `jpeg`, `jpe`), case-insensitively. Do not infer thumbnails from image size or file-name suffix alone. Other files, including HEIF stills and XML sidecars, remain eligible for copying.
3. Match the canonical source root joined to the source-relative file path. This covers card-root sources, sources rooted at M4ROOT or THMBNL, and M4ROOT layouts without a PRIVATE ancestor. A standalone THMBNL directory outside M4ROOT does not trigger exclusion.
4. Filter only the scanned source file list, before totals, metadata-based mapping, collision resolution, multi-source deduplication and copy-history comparison. Dry Run, ordinary sync, cached-Dry-Run sync and orphan scan therefore plan from the same eligible files. Scan-phase progress may still include the files visited before filtering; final comparison/copy totals exclude thumbnails.
5. Mirroring (`save_rule = None`) copies these files as before. Do not add a global exclusion pattern or alter the general image classifier. A full-card preservation workflow should use mirroring and retain the original directory structure.
6. Do not remove or relocate files already copied into Photo. Under camera presets, files no longer expected by the current source mapping can appear in the existing orphan review, including old thumbnail copies. They remain present until the user invokes cleanup. The usual orphan behavior and all-source availability requirement from ADR-0039 continue to apply.
7. Keep camera presets organized by the desired destination layout, rather than duplicating them per manufacturer. Existing extension and directory hints already cover Sony, Canon, Nikon, Fujifilm, Olympus, Panasonic, GoPro and DJI formats to varying degrees. Add narrowly verified vendor hints and regression cases as real layouts require them; do not imply universal model or metadata support.

This extends ADR-0037 with a camera-preset source exclusion before its existing mapping rules. General first-match mapping and unmatched-file fallback continue to apply to the remaining files.

## Consequences

- Actual JPEG/HEIF photographs continue to copy, including small images and images sharing a thumbnail-like name.
- Camera imports no longer fill photo folders with Sony video previews or let those previews claim target names.
- Existing preset configurations benefit without rewriting user YAML. The policy is tied to preset IDs and cannot be toggled within an edited built-in preset; mirroring or a custom template remains available when previews must be preserved.
- Previously copied thumbnail names are not tracked as a separate persistent category. Cleanup follows the normal mapping-based orphan review and can also report older paths affected by collision suffix changes.
- Exact camera and editing-application acceptance still requires testing with real media. The regression fixtures exercise filesystem copy behavior, not video decoding or camera database restoration.

## Alternatives considered

- **Move previews to Proxy:** rejected because Proxy represents playable low-resolution video, not still previews.
- **Move previews to Video/Thumbnails by default:** preserves previews but adds files that ordinary media imports do not need; a future explicit preservation option can provide this if requested.
- **Exclude all JPGs, small images, or all THMBNL directories globally:** rejected because it would omit real photographs or change mirroring/custom-template behavior.
- **Add a persisted exclusion/action schema to save rules:** deferred; the bounded Sony preset correction does not require a config migration or a new editor/API feature.
- **Create a separate set of templates for every manufacturer:** deferred; manufacturer detection and destination layout are independent, and duplicating the four layouts per brand increases maintenance without improving the currently supported paths.

## Verification

- Regression tests reproduce the old inclusion, then cover all four presets, JPEG/HEIF preservation, case-insensitive paths, nested source roots, direct and cached-Dry-Run copy paths, repeat runs, mirroring/custom-template preservation and orphan review.
- Unit tests bound the Sony layout detector to the intended directory pair and JPEG extensions.
