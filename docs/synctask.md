# SyncTask Guide

SyncTask is the reusable backup unit inside SyncWatcher. It stores a Source, a Target, and the options that define how the copy job should behave.

## Dashboard

The dashboard is the first screen users see. It shows task state, progress, and quick controls in one view.

## Add Or Edit A Task

![SyncTask editor](../manual/SCR-20260324-synctask-0.png)

Create a new SyncTask or edit an existing one by choosing the Source, Target, and task options.

The task editor keeps the main controls close together so a recurring workflow can be adjusted quickly.

## Removable Storage Targets

You can choose removable storage such as an SD card as the Target. Combined with `watchmode`, this can also fit workflows that copy automatically and unmount after sync.

## Checksum Mode

![Checksum mode](../manual/SCR-20260324-synctask-3-checksum.png)

Use checksum mode when post-copy verification matters more than speed. After the copy completes, SyncWatcher validates the copied files again.

## Watch Mode

![Watch mode](../manual/SCR-20260324-synctask-4-watchmode.png)

When `watchmode` is enabled, SyncWatcher watches the Source folder and starts a new copy run when files change.

## Excluded File Types

![Exclude file types](../manual/SCR-20260324-synctask-5-excluset.png)

Choose file types that should be excluded from copying. Additional patterns can be added in `Settings`.

## Save Rules

Choose a **Save rule** in the task editor to sort copied files into folders and rename them instead of mirroring the source layout. The default, *Mirror source folder structure*, behaves exactly as before.

Built-in templates:

- **Camera: by file type** - `Video/`, `Video/Proxy/`, `RAW/`, `Photo/`, `Metadata/`, `Other/` folders, original file names.
- **Camera: by capture date, then type** - `2026-10-22/RAW/DSC00001.ARW`.
- **Camera: by capture date** - `2026/2026-10-22/DSC00001.ARW`, all types together.
- **Camera: dated folders and file names** - `2026-10-22/RAW/20261022_140355_DSC00001.ARW`.

The three templates that sort by type store proxies where editing apps look for them, under the original clip's name: Sony `C0001S03.MP4` becomes `Video/Proxy/C0001.MP4`, beside `Video/C0001.MP4`. The *by capture date* template keeps every file together under its original name. If you need `_Proxy` names, for example for Premiere Pro, set the proxy rule's file name to `{clip}_Proxy.{ext}`. Built-in templates created by an earlier version are not changed automatically. To use the new layout, reset the built-in templates or edit the proxy rule yourself. A reset discards your edits to the built-in templates.

Built-in template names and descriptions are shown in the app language. If you edit a name or description, your text is shown as saved.

All four built-in camera presets exclude video preview JPEGs (`.jpg`, `.jpeg`, `.jpe`) directly inside Sony `M4ROOT/THMBNL`, ignoring directory/extension case. This also works when the Source is M4ROOT or THMBNL itself. Ordinary JPEG/HEIF photos, video, proxies and XML sidecars continue to copy. The policy also applies to built-in presets with edited names or target rules; custom templates with their own IDs and **Mirror source folder structure** retain their existing behavior. Use mirroring for full-card preservation. Source files are never deleted by this exclusion. Thumbnail copies already in Photo are not automatically removed or moved, but may appear in the existing orphan review.

Camera presets are shared across manufacturers. Classification recognizes RAW extensions (for example Sony ARW, Canon CR2/CR3, Nikon NEF/NRW, Fujifilm RAF, Olympus ORF and Panasonic RW2), plus common photo/video extensions. Proxy detection recognizes Sony SUB folders/video names ending in S0n, PROXY/PROXIES folders, GoPro LRV and DJI LRF files. A separate preset per manufacturer is not required; this does not imply support for every model-specific format or capture-metadata layout.

Templates are edited in `Settings` > `Save Rule Templates`. A template is an ordered list of rules; each rule matches file types (proxy, video, RAW, photo, metadata, other) and/or extensions and defines a folder template and a file name template. The first matching rule wins and unmatched files keep their original relative path. Tokens such as `{yyyy}`, `{MM}`, `{dd}`, `{HH}`, `{mm}`, `{ss}`, `{date}`, `{datetime}`, `{name}`, `{clip}`, `{ext}`, `{category}`, `{camera}`, `{iso}`, `{fnumber}` and `{shutter}` are filled from the capture date and EXIF data; the editor shows a live preview on sample files.

Date tokens always use the year-first ISO order regardless of the system language or region: `{date}` is `yyyy-MM-dd`, `{time}` is `HHmmss`, and `{datetime}` is `yyyyMMdd_HHmmss`. Target paths therefore never change when you switch the Mac's language, so the next sync does not see files as new or as deletion candidates. If you want a day-month-year or month-day-year order, compose it yourself with `{dd}-{MM}-{yyyy}` or `{MM}-{dd}-{yyyy}`; note that only year-first folder names sort chronologically in the Finder.

Capture time and camera values are read from JPEG, HEIF/HEIC and TIFF-based RAW files (ARW, NEF, CR2, DNG, ORF, RW2, RAF and similar). MP4/MOV clips use the Sony XML sidecar when present, otherwise the file header. Formats without supported metadata (CR3, MXF, AVI and others) fall back to the file's modified time.

Dry Run and sync results show `→ target path` next to files whose destination differs from the source path, and the orphan finder understands the mapped layout.

## Organize Proxy Folders

Choose a folder in **Proxy Folders** in the sidebar to find proxies that are already stored in it, including all subfolders, and move them into a `Proxy` folder beside their original clips.

- Name them like the original (DaVinci Resolve, Final Cut Pro) or `<original>_Proxy` (Premiere Pro). You can switch between the two later.
- The list of moves is shown first, and nothing moves until you confirm. There is no automatic undo. Originals are never moved and existing files are never replaced.
- A proxy is left alone, with the reason shown, when its original is missing or ambiguous, or when the recording time in the video header differs.
- Camera card structures (`M4ROOT`, `XDROOT`, `DCIM`, Panasonic P2 `CONTENTS`), app libraries, symbolic links and `.LRV`/`.LRF` files are not touched.
- Nothing is moved while a sync is running. If the folder is a task's Target, change its save rule to the same layout **first**. Otherwise the moved proxies appear as deletion candidates, and the next sync can copy them to the old location again. If the folder is mirrored elsewhere, the proxies are copied there again at the new location and the old copies remain as deletion candidates.

### Link Proxies in Final Cut Pro

Final Cut Pro does not link proxies automatically, even when the `Proxy` folder is beside the originals. Organize the proxies with the **same name as the original**, then link them yourself.

1. Import only the original clips, not the `Proxy` folder.
2. Select all the clips to link in the browser and choose `File` > `Relink Files` > `Proxy Media`.
3. Click `Locate All` and select a parent folder that contains both the originals and the proxies.
4. Check the number of matched files and click `Relink Files`. This cannot be undone.

Once linked, the mark beside `Proxy` in the clip's Info inspector turns green. Checked in Final Cut Pro 13.0.1 with Sony a7 V clips.

## Skip Media Already Copied

Turn on **Don't copy media again once copied** in the task editor when you cull, rename or move photos in the Target and do not want them back on the next sync.

- The task remembers every photo, RAW file and video (including proxy clips) it copied, and those that were already identical in the Target when the option was on. Other files, including XML/XMP/THM sidecars, are synced as usual.
- A file counts as already copied when its file name, size and capture time (from EXIF or the video header; the modified time if neither exists) match. A reformatted card that reuses `DSC00001.JPG` for a new shot is copied, because its capture time differs.
- Only a real sync adds to the history; Dry Run only reads it. Dry Run shows how many files will be skipped and lists them.
- The history belongs to this task and its Target. Changing the Target starts a new, empty history, so a new drive receives every file. The history is deleted with the task.

## Task Card Controls

1. Checksum mode indicator
2. `watchmode` enabled indicator
3. `autounmount` mode indicator
4. `dry-run` button to preview changes without copying
5. Manual copy button
6. `watchmode` toggle button
7. Deleted-item finder for files present only in Target

After a `dry-run` completes, the result screen can launch `Sync Now` directly from the cached Dry Run result. Manual sync now also shows the pre-copy scan and compare phase so users can see which path is currently being inspected before file copying starts.
