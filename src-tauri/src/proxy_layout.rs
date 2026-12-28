//! 이미 저장된 폴더에서 프록시를 편집기가 찾는 구조로 바꾼다 (ADR-0043).
//!
//! `…/Proxy/C0001S03.MP4` + `…/Video/C0001.MP4` → `…/Video/Proxy/C0001.MP4`
//!
//! 프록시만 옮기고 원본은 건드리지 않는다. 짝이 확실하지 않으면 옮기지 않고 이유를 돌려준다.

use std::collections::{HashMap, HashSet};
use std::ffi::CString;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use walkdir::{DirEntry, WalkDir};

use crate::save_rules::classify::{
    lowercase_extension, strip_sony_proxy_suffix, PROXY_DIR_NAMES, VIDEO_EXTENSIONS,
};
use crate::save_rules::metadata::read_embedded_captured_at;
use crate::save_rules::{classify, MediaCategory};

const PROXY_FOLDER: &str = "Proxy";
const PROXY_NAME_SUFFIX: &str = "_Proxy";

/// 카드 구조를 바꾸면 카메라나 편집기가 카드로 인식하지 못하므로 들어가지 않는 폴더.
const CARD_DIR_NAMES: &[&str] = &["M4ROOT", "XDROOT", "DCIM"];

/// Finder에서 파일처럼 보이는 폴더. 안의 구조는 만든 앱의 것이다.
const PACKAGE_EXTENSIONS: &[&str] = &[
    "app",
    "bundle",
    "fcpbundle",
    "imovielibrary",
    "photoslibrary",
    "dra",
    "lrdata",
    "cocatalog",
];

/// 같은 촬영으로 볼 수 있는 원본·프록시 헤더 생성 시각의 최대 차이.
const MAX_CAPTURE_DIFFERENCE_SECS: i64 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ProxyNaming {
    /// 원본과 같은 이름 (DaVinci Resolve, Final Cut Pro)
    SameName,
    /// 원본 이름 뒤에 `_Proxy` (Premiere Pro)
    ProxySuffix,
}

/// 선택한 폴더 기준 상대 경로로 나타낸 이동 하나.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyMove {
    pub from: String,
    pub to: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ProxySkipReason {
    NoOriginal,
    AmbiguousOriginal,
    CaptureTimeMismatch,
    TargetExists,
    CameraCard,
    Unreadable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxySkip {
    pub path: String,
    pub reason: ProxySkipReason,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyLayoutPlan {
    pub moves: Vec<ProxyMove>,
    pub already_organized: usize,
    pub skipped: Vec<ProxySkip>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyMoveFailure {
    pub path: String,
    pub error: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyLayoutResult {
    pub moved: usize,
    /// 미리보기 뒤에 파일이 바뀌어 옮기지 않은 수
    pub changed_since_preview: usize,
    pub failures: Vec<ProxyMoveFailure>,
}

fn name_matches(name: &std::ffi::OsStr, candidates: &[&str]) -> bool {
    name.to_str()
        .is_some_and(|name| candidates.iter().any(|c| c.eq_ignore_ascii_case(name)))
}

fn is_hidden(entry: &DirEntry) -> bool {
    entry.depth() > 0 && entry.file_name().as_bytes().starts_with(b".")
}

fn is_package(path: &Path) -> bool {
    PACKAGE_EXTENSIONS.contains(&lowercase_extension(path).as_str())
}

/// Panasonic P2의 `CONTENTS`는 흔한 폴더 이름이라 안의 구조까지 맞을 때만 카드로 본다.
fn is_camera_card(folder: &Path) -> bool {
    let Some(name) = folder.file_name() else {
        return false;
    };
    name_matches(name, CARD_DIR_NAMES)
        || (name_matches(name, &["CONTENTS"])
            && ["CLIP", "VIDEO"]
                .iter()
                .all(|child| folder.join(child).is_dir()))
}

fn file_stem(path: &Path) -> &str {
    path.file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or_default()
}

/// 프록시 이름에서 가능한 원본 이름들. 그대로인 이름이 먼저다.
fn original_stems(proxy_stem: &str) -> Vec<&str> {
    let mut stems = vec![proxy_stem];
    if let Some(stripped) = strip_sony_proxy_suffix(proxy_stem) {
        stems.push(stripped);
    }
    if let Some(split) = proxy_stem.len().checked_sub(PROXY_NAME_SUFFIX.len()) {
        if split > 0
            && proxy_stem.is_char_boundary(split)
            && proxy_stem[split..].eq_ignore_ascii_case(PROXY_NAME_SUFFIX)
        {
            stems.push(&proxy_stem[..split]);
        }
    }
    stems
}

struct Originals {
    by_folder_and_stem: HashMap<(PathBuf, String), Vec<PathBuf>>,
    child_folders: HashMap<PathBuf, Vec<PathBuf>>,
}

impl Originals {
    fn in_folder(&self, folder: &Path, stem: &str) -> &[PathBuf] {
        self.by_folder_and_stem
            .get(&(folder.to_path_buf(), stem.to_string()))
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    /// 가까운 곳부터 찾는다: 같은 폴더 → 프록시 폴더의 상위 → 프록시 폴더의 형제.
    /// 카메라는 날마다 번호를 다시 쓰므로 프록시 전용 폴더가 아니면 같은 폴더만 본다.
    fn find(&self, proxy: &Path) -> Result<PathBuf, ProxySkipReason> {
        let folder = proxy.parent().unwrap_or(Path::new(""));
        let mut tiers: Vec<Vec<PathBuf>> = vec![vec![folder.to_path_buf()]];
        let is_proxy_folder = folder
            .file_name()
            .is_some_and(|name| name_matches(name, PROXY_DIR_NAMES));
        if let (true, Some(parent)) = (is_proxy_folder, folder.parent()) {
            tiers.push(vec![parent.to_path_buf()]);
            tiers.push(self.child_folders.get(parent).cloned().unwrap_or_default());
        }
        let mut stems = original_stems(file_stem(proxy));
        // Sony는 SUB 안의 프록시에 항상 접미사를 붙인다. 이름이 그대로면 보조 카메라의 원본일 수 있다.
        if folder
            .file_name()
            .is_some_and(|name| name_matches(name, &["SUB"]))
        {
            stems.remove(0);
        }
        for tier in tiers {
            for stem in &stems {
                let mut found = tier.iter().flat_map(|folder| self.in_folder(folder, stem));
                if let Some(first) = found.next() {
                    return if found.next().is_some() {
                        Err(ProxySkipReason::AmbiguousOriginal)
                    } else {
                        Ok(first.clone())
                    };
                }
            }
        }
        Err(ProxySkipReason::NoOriginal)
    }
}

/// 둘 다 헤더 생성 시각이 있고 서로 다르면 이름만 같은 다른 촬영이다.
fn capture_times_differ(original: &Path, proxy: &Path) -> bool {
    match (
        read_embedded_captured_at(original),
        read_embedded_captured_at(proxy),
    ) {
        (Some(a), Some(b)) => (a - b).num_seconds().abs() > MAX_CAPTURE_DIFFERENCE_SECS,
        _ => false,
    }
}

fn is_same_file(a: &Path, b: &Path) -> bool {
    match (a.symlink_metadata(), b.symlink_metadata()) {
        (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
        _ => false,
    }
}

/// 폴더를 하위까지 훑어 옮길 프록시를 정한다. 파일은 바꾸지 않는다.
pub fn plan(root: &Path, naming: ProxyNaming) -> Result<ProxyLayoutPlan, String> {
    let root = root
        .canonicalize()
        .map_err(|error| format!("Cannot open folder: {error}"))?;
    if !root.is_dir() {
        return Err("Selected path is not a folder".to_string());
    }
    if root.ancestors().any(is_camera_card) {
        return Ok(ProxyLayoutPlan {
            skipped: vec![ProxySkip {
                path: root.to_string_lossy().to_string(),
                reason: ProxySkipReason::CameraCard,
            }],
            ..ProxyLayoutPlan::default()
        });
    }

    let mut plan = ProxyLayoutPlan::default();
    let mut proxies: Vec<PathBuf> = Vec::new();
    let mut originals = Originals {
        by_folder_and_stem: HashMap::new(),
        child_folders: HashMap::new(),
    };

    let mut walker = WalkDir::new(&root)
        .follow_links(false)
        .sort_by_file_name()
        .into_iter();
    while let Some(entry) = walker.next() {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                let path = error.path().unwrap_or(&root);
                plan.skipped.push(ProxySkip {
                    path: path
                        .strip_prefix(&root)
                        .unwrap_or(path)
                        .to_string_lossy()
                        .to_string(),
                    reason: ProxySkipReason::Unreadable,
                });
                continue;
            }
        };
        let Ok(relative) = entry.path().strip_prefix(&root).map(Path::to_path_buf) else {
            continue;
        };
        if entry.file_type().is_dir() {
            if is_hidden(&entry) || is_package(entry.path()) {
                walker.skip_current_dir();
                continue;
            }
            if is_camera_card(entry.path()) {
                plan.skipped.push(ProxySkip {
                    path: relative.to_string_lossy().to_string(),
                    reason: ProxySkipReason::CameraCard,
                });
                walker.skip_current_dir();
                continue;
            }
            if let Some(parent) = relative.parent() {
                originals
                    .child_folders
                    .entry(parent.to_path_buf())
                    .or_default()
                    .push(relative);
            }
            continue;
        }
        if !entry.file_type().is_file()
            || is_hidden(&entry)
            || relative.to_str().is_none()
            || !VIDEO_EXTENSIONS.contains(&lowercase_extension(&relative).as_str())
        {
            continue;
        }
        if classify(&relative) == MediaCategory::Proxy {
            proxies.push(relative);
        } else {
            let folder = relative.parent().unwrap_or(Path::new("")).to_path_buf();
            let stem = file_stem(&relative).to_string();
            originals
                .by_folder_and_stem
                .entry((folder, stem))
                .or_default()
                .push(relative);
        }
    }

    // 대소문자를 구분하지 않는 볼륨에서도 두 프록시가 같은 곳으로 가지 않게 한다.
    let mut taken: HashSet<String> = HashSet::new();
    for proxy in proxies {
        match destination(&root, &proxy, &originals, naming) {
            Ok(target) => {
                if target == proxy || is_same_file(&root.join(&target), &root.join(&proxy)) {
                    plan.already_organized += 1;
                    taken.insert(target.to_string_lossy().to_lowercase());
                } else if root.join(&target).symlink_metadata().is_ok()
                    || !taken.insert(target.to_string_lossy().to_lowercase())
                {
                    plan.skipped.push(ProxySkip {
                        path: proxy.to_string_lossy().to_string(),
                        reason: ProxySkipReason::TargetExists,
                    });
                } else {
                    plan.moves.push(ProxyMove {
                        from: proxy.to_string_lossy().to_string(),
                        to: target.to_string_lossy().to_string(),
                    });
                }
            }
            Err(reason) => plan.skipped.push(ProxySkip {
                path: proxy.to_string_lossy().to_string(),
                reason,
            }),
        }
    }
    Ok(plan)
}

fn destination(
    root: &Path,
    proxy: &Path,
    originals: &Originals,
    naming: ProxyNaming,
) -> Result<PathBuf, ProxySkipReason> {
    let original = originals.find(proxy)?;
    if capture_times_differ(&root.join(&original), &root.join(proxy)) {
        return Err(ProxySkipReason::CaptureTimeMismatch);
    }
    let suffix = match naming {
        ProxyNaming::SameName => "",
        ProxyNaming::ProxySuffix => PROXY_NAME_SUFFIX,
    };
    let extension = proxy
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default();
    Ok(original
        .parent()
        .unwrap_or(Path::new(""))
        .join(PROXY_FOLDER)
        .join(format!("{}{suffix}.{extension}", file_stem(&original))))
}

/// 미리보기에서 승인된 이동만 실행한다. 다시 훑은 결과에 그대로 있는 항목만 옮기므로
/// 호출자가 보낸 임의의 경로는 실행되지 않는다.
pub fn apply(
    root: &Path,
    naming: ProxyNaming,
    approved: &[ProxyMove],
) -> Result<ProxyLayoutResult, String> {
    let current = plan(root, naming)?;
    let root = root
        .canonicalize()
        .map_err(|error| format!("Cannot open folder: {error}"))?;
    let approved: HashSet<&ProxyMove> = approved.iter().collect();
    let runnable: Vec<&ProxyMove> = current
        .moves
        .iter()
        .filter(|item| approved.contains(item))
        .collect();

    let mut result = ProxyLayoutResult {
        changed_since_preview: approved.len() - runnable.len(),
        ..ProxyLayoutResult::default()
    };
    let mut emptied: HashSet<PathBuf> = HashSet::new();
    for item in runnable {
        match move_proxy(&root, Path::new(&item.from), Path::new(&item.to)) {
            Ok(()) => {
                result.moved += 1;
                if let Some(folder) = Path::new(&item.from).parent() {
                    emptied.insert(folder.to_path_buf());
                }
            }
            Err(error) => result.failures.push(ProxyMoveFailure {
                path: item.from.clone(),
                error: error.to_string(),
            }),
        }
    }
    for folder in emptied {
        let is_proxy_folder = folder
            .file_name()
            .is_some_and(|name| name_matches(name, PROXY_DIR_NAMES));
        if is_proxy_folder {
            remove_folder_if_empty(&root.join(folder));
        }
    }
    Ok(result)
}

fn move_proxy(root: &Path, from: &Path, to: &Path) -> io::Result<()> {
    let target_folder = to
        .parent()
        .ok_or_else(|| io::Error::other("Destination has no folder"))?;
    ensure_real_folders(root, from.parent().unwrap_or(Path::new("")))?;
    ensure_real_folders(root, target_folder.parent().unwrap_or(Path::new("")))?;
    let created = match std::fs::create_dir(root.join(target_folder)) {
        Ok(()) => true,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => false,
        Err(error) => return Err(error),
    };
    let moved = ensure_real_folders(root, target_folder)
        .and_then(|()| rename_without_replacing(&root.join(from), &root.join(to)));
    if moved.is_err() && created {
        let _ = std::fs::remove_dir(root.join(target_folder));
    }
    moved
}

/// 훑은 뒤 폴더가 링크로 바뀌어 선택한 폴더 밖으로 나가는 일을 막는다 (ADR-0030).
fn ensure_real_folders(root: &Path, relative: &Path) -> io::Result<()> {
    let mut current = root.to_path_buf();
    for component in relative.components() {
        let Component::Normal(name) = component else {
            return Err(io::Error::other("Unexpected path component"));
        };
        current.push(name);
        if !current.symlink_metadata()?.is_dir() {
            return Err(io::Error::other(format!(
                "Not a real folder: {}",
                current.display()
            )));
        }
    }
    Ok(())
}

fn rename_without_replacing(from: &Path, to: &Path) -> io::Result<()> {
    let from_c = CString::new(from.as_os_str().as_bytes())?;
    let to_c = CString::new(to.as_os_str().as_bytes())?;
    // SAFETY: 두 포인터는 호출이 끝날 때까지 살아 있는 NUL 종료 문자열이다.
    let status =
        unsafe { nix::libc::renamex_np(from_c.as_ptr(), to_c.as_ptr(), nix::libc::RENAME_EXCL) };
    if status == 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    if !matches!(
        error.raw_os_error(),
        Some(nix::libc::ENOTSUP) | Some(nix::libc::EINVAL)
    ) {
        return Err(error);
    }
    // 일부 네트워크·외장 파일 시스템은 RENAME_EXCL을 지원하지 않는다.
    if to.symlink_metadata().is_ok() {
        return Err(io::Error::from(io::ErrorKind::AlreadyExists));
    }
    std::fs::rename(from, to)
}

/// Finder가 만든 `.DS_Store`만 남은 폴더도 빈 폴더로 본다.
fn remove_folder_if_empty(folder: &Path) {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return;
    };
    let names: Vec<_> = entries
        .map(|entry| entry.map(|entry| entry.file_name()))
        .collect();
    if names
        .iter()
        .any(|name| !matches!(name, Ok(name) if name == ".DS_Store"))
    {
        return;
    }
    if !names.is_empty() {
        let _ = std::fs::remove_file(folder.join(".DS_Store"));
    }
    let _ = std::fs::remove_dir(folder);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::save_rules::isobmff::test_support::build_mp4;
    use std::fs;
    use tempfile::TempDir;

    fn write(root: &Path, relative: &str, content: &[u8]) {
        let path = root.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn tree(files: &[&str]) -> TempDir {
        let dir = TempDir::new().unwrap();
        for file in files {
            write(dir.path(), file, file.as_bytes());
        }
        dir
    }

    fn moves(plan: &ProxyLayoutPlan) -> Vec<(&str, &str)> {
        plan.moves
            .iter()
            .map(|item| (item.from.as_str(), item.to.as_str()))
            .collect()
    }

    fn reasons(plan: &ProxyLayoutPlan) -> Vec<(&str, ProxySkipReason)> {
        plan.skipped
            .iter()
            .map(|item| (item.path.as_str(), item.reason))
            .collect()
    }

    #[test]
    fn moves_nested_dated_proxies_next_to_their_originals() {
        let dir = tree(&[
            "a7m5/2026-12-25/Video/20261225_1_C0001.MP4",
            "a7m5/2026-12-25/Proxy/20261225_1_C0001S03.MP4",
            "a7m5/2026-12-26/Video/20261226_1_C0001.MP4",
            "a7m5/2026-12-26/Proxy/20261226_1_C0001S03.MP4",
            "a7m5/2026-12-26/Proxy/.DS_Store",
            "a7m5/2026-12-26/Photo/DSC0S03.JPG",
        ]);
        let first = plan(dir.path(), ProxyNaming::SameName).unwrap();
        assert_eq!(
            moves(&first),
            vec![
                (
                    "a7m5/2026-12-25/Proxy/20261225_1_C0001S03.MP4",
                    "a7m5/2026-12-25/Video/Proxy/20261225_1_C0001.MP4"
                ),
                (
                    "a7m5/2026-12-26/Proxy/20261226_1_C0001S03.MP4",
                    "a7m5/2026-12-26/Video/Proxy/20261226_1_C0001.MP4"
                ),
            ]
        );
        assert!(first.skipped.is_empty());

        let result = apply(dir.path(), ProxyNaming::SameName, &first.moves).unwrap();
        assert_eq!((result.moved, result.failures.len()), (2, 0));
        assert_eq!(
            fs::read(
                dir.path()
                    .join("a7m5/2026-12-26/Video/Proxy/20261226_1_C0001.MP4")
            )
            .unwrap(),
            b"a7m5/2026-12-26/Proxy/20261226_1_C0001S03.MP4"
        );
        assert!(!dir.path().join("a7m5/2026-12-26/Proxy").exists());
        assert!(dir
            .path()
            .join("a7m5/2026-12-26/Video/20261226_1_C0001.MP4")
            .exists());

        let second = plan(dir.path(), ProxyNaming::SameName).unwrap();
        assert_eq!((second.moves.len(), second.already_organized), (0, 2));
    }

    #[test]
    fn switches_between_both_naming_styles() {
        let dir = tree(&["Video/C0001.MP4", "Video/Proxy/C0001.MP4"]);
        let to_suffix = plan(dir.path(), ProxyNaming::ProxySuffix).unwrap();
        assert_eq!(
            moves(&to_suffix),
            vec![("Video/Proxy/C0001.MP4", "Video/Proxy/C0001_Proxy.MP4")]
        );
        apply(dir.path(), ProxyNaming::ProxySuffix, &to_suffix.moves).unwrap();
        let back = plan(dir.path(), ProxyNaming::SameName).unwrap();
        assert_eq!(
            moves(&back),
            vec![("Video/Proxy/C0001_Proxy.MP4", "Video/Proxy/C0001.MP4")]
        );
    }

    #[test]
    fn flat_folders_only_match_originals_in_the_same_folder() {
        // 날짜별 폴더에서 카메라 번호가 반복돼도 다른 날의 원본과 짝짓지 않는다.
        let dir = tree(&[
            "2026-12-25/C0001.MP4",
            "2026-12-26/C0001S03.MP4",
            "2026-12-26/C0002.MP4",
            "2026-12-26/C0002S03.MP4",
        ]);
        let plan = plan(dir.path(), ProxyNaming::SameName).unwrap();
        assert_eq!(
            moves(&plan),
            vec![("2026-12-26/C0002S03.MP4", "2026-12-26/Proxy/C0002.MP4")]
        );
        assert_eq!(
            reasons(&plan),
            vec![("2026-12-26/C0001S03.MP4", ProxySkipReason::NoOriginal)]
        );
    }

    #[test]
    fn uncertain_pairs_are_reported_and_left_alone() {
        let dir = tree(&[
            "Proxy/A.MP4",
            "CamA/A.MP4",
            "CamB/A.MP4",
            "Proxy/B.MP4",
            "CamA/B.MP4",
            "CamA/Proxy/B.MP4",
            "Proxy/C.MP4",
        ]);
        let plan = plan(dir.path(), ProxyNaming::SameName).unwrap();
        assert!(plan.moves.is_empty());
        assert_eq!(plan.already_organized, 1);
        assert_eq!(
            reasons(&plan),
            vec![
                ("Proxy/A.MP4", ProxySkipReason::AmbiguousOriginal),
                ("Proxy/B.MP4", ProxySkipReason::TargetExists),
                ("Proxy/C.MP4", ProxySkipReason::NoOriginal),
            ]
        );
    }

    #[test]
    fn two_proxies_never_share_one_destination() {
        let dir = tree(&["Video/C1.MP4", "Proxy/C1S03.MP4", "Proxy/C1.MP4"]);
        let plan = plan(dir.path(), ProxyNaming::SameName).unwrap();
        assert_eq!(plan.moves.len(), 1);
        assert_eq!(plan.skipped[0].reason, ProxySkipReason::TargetExists);
    }

    #[test]
    fn same_name_with_a_different_capture_time_is_not_a_pair() {
        let dir = TempDir::new().unwrap();
        let base = 3_800_000_000;
        write(dir.path(), "Video/C1.MP4", &build_mp4(base, false, true));
        write(
            dir.path(),
            "Proxy/C1S03.MP4",
            &build_mp4(base + 60, false, true),
        );
        write(dir.path(), "Video/C2.MP4", &build_mp4(base, false, true));
        write(
            dir.path(),
            "Proxy/C2S03.MP4",
            &build_mp4(base + 1, false, true),
        );
        let plan = plan(dir.path(), ProxyNaming::SameName).unwrap();
        assert_eq!(
            moves(&plan),
            vec![("Proxy/C2S03.MP4", "Video/Proxy/C2.MP4")]
        );
        assert_eq!(
            reasons(&plan),
            vec![("Proxy/C1S03.MP4", ProxySkipReason::CaptureTimeMismatch)]
        );
    }

    #[test]
    fn camera_cards_packages_and_links_are_not_touched() {
        let dir = tree(&[
            "Card/PRIVATE/M4ROOT/CLIP/C0001.MP4",
            "Card/PRIVATE/M4ROOT/SUB/C0001S03.MP4",
            "Edit.fcpbundle/Video/C0001.MP4",
            "Edit.fcpbundle/Proxy/C0001S03.MP4",
            "Real/Video/C0001.MP4",
        ]);
        let outside = tree(&["C0001S03.MP4"]);
        std::os::unix::fs::symlink(outside.path(), dir.path().join("Real/Proxy")).unwrap();

        let plan_all = plan(dir.path(), ProxyNaming::SameName).unwrap();
        assert!(plan_all.moves.is_empty());
        assert_eq!(
            reasons(&plan_all),
            vec![("Card/PRIVATE/M4ROOT", ProxySkipReason::CameraCard)]
        );
        let inside_card = plan(
            &dir.path().join("Card/PRIVATE/M4ROOT/SUB"),
            ProxyNaming::SameName,
        )
        .unwrap();
        assert!(inside_card.moves.is_empty());
        assert_eq!(inside_card.skipped[0].reason, ProxySkipReason::CameraCard);
    }

    #[test]
    fn professional_card_copies_are_not_touched() {
        let dir = tree(&[
            "Contents/Proxy/C1S03.MP4",
            "Contents/Video/C1.MP4",
            "P2/CONTENTS/CLIP/0001AB.XML",
            "P2/CONTENTS/PROXY/0001AB.MP4",
            "P2/CONTENTS/VIDEO/0001AB.MXF",
            "XDROOT/Clip/C0001.MXF",
            "XDROOT/Sub/C0001S03.MP4",
        ]);
        let all = plan(dir.path(), ProxyNaming::SameName).unwrap();
        assert_eq!(
            moves(&all),
            vec![("Contents/Proxy/C1S03.MP4", "Contents/Video/Proxy/C1.MP4")]
        );
        assert_eq!(
            reasons(&all),
            vec![
                ("P2/CONTENTS", ProxySkipReason::CameraCard),
                ("XDROOT", ProxySkipReason::CameraCard),
            ]
        );
        let inside = plan(&dir.path().join("P2/CONTENTS/PROXY"), ProxyNaming::SameName).unwrap();
        assert_eq!(inside.skipped[0].reason, ProxySkipReason::CameraCard);
    }

    #[test]
    fn sub_folder_needs_the_sony_suffix() {
        let dir = tree(&[
            "Main/C0001.MXF",
            "Main/C0002.MP4",
            "Sub/C0001.MXF",
            "Sub/C0002S03.MP4",
        ]);
        let plan = plan(dir.path(), ProxyNaming::SameName).unwrap();
        assert_eq!(
            moves(&plan),
            vec![("Sub/C0002S03.MP4", "Main/Proxy/C0002.MP4")]
        );
        assert_eq!(
            reasons(&plan),
            vec![("Sub/C0001.MXF", ProxySkipReason::NoOriginal)]
        );
    }

    #[test]
    fn a_failed_move_leaves_no_new_folder() {
        let dir = tree(&["Video/C1.MP4", "Proxy/other.txt"]);
        let from = Path::new("Proxy/C1S03.MP4");
        assert!(move_proxy(dir.path(), from, Path::new("Video/Proxy/C1.MP4")).is_err());
        assert!(!dir.path().join("Video/Proxy").exists());
    }

    #[test]
    fn a_linked_destination_folder_is_refused() {
        let dir = tree(&["Video/C1.MP4", "Proxy/C1S03.MP4"]);
        let outside = TempDir::new().unwrap();
        std::os::unix::fs::symlink(outside.path(), dir.path().join("Video/Proxy")).unwrap();
        let planned = plan(dir.path(), ProxyNaming::SameName).unwrap();
        let result = apply(dir.path(), ProxyNaming::SameName, &planned.moves).unwrap();
        assert_eq!((result.moved, result.failures.len()), (0, 1));
        assert!(dir.path().join("Proxy/C1S03.MP4").exists());
        assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);
    }

    #[test]
    fn apply_runs_only_moves_that_are_still_planned() {
        let dir = tree(&["Video/C1.MP4", "Proxy/C1S03.MP4", "notes.txt"]);
        let forged = vec![
            ProxyMove {
                from: "notes.txt".to_string(),
                to: "../notes.txt".to_string(),
            },
            ProxyMove {
                from: "Proxy/C1S03.MP4".to_string(),
                to: "elsewhere.MP4".to_string(),
            },
        ];
        let result = apply(dir.path(), ProxyNaming::SameName, &forged).unwrap();
        assert_eq!((result.moved, result.changed_since_preview), (0, 2));
        assert!(dir.path().join("Proxy/C1S03.MP4").exists());

        let planned = plan(dir.path(), ProxyNaming::SameName).unwrap();
        write(dir.path(), "Video/Proxy/C1.MP4", b"appeared later");
        let result = apply(dir.path(), ProxyNaming::SameName, &planned.moves).unwrap();
        assert_eq!((result.moved, result.changed_since_preview), (0, 1));
        assert_eq!(
            fs::read(dir.path().join("Video/Proxy/C1.MP4")).unwrap(),
            b"appeared later"
        );
    }

    #[test]
    fn rename_never_replaces_an_existing_file() {
        let dir = tree(&["a", "b"]);
        let error =
            rename_without_replacing(&dir.path().join("a"), &dir.path().join("b")).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(dir.path().join("b")).unwrap(), b"b");
    }

    /// `src/views/ProxyLayoutView.tsx`의 타입과 맞춰야 하는 명령 입출력 형식.
    #[test]
    fn command_payloads_match_the_frontend_types() {
        use serde_json::{from_value, json, to_value};
        assert_eq!(
            from_value::<ProxyNaming>(json!("sameName")).unwrap(),
            ProxyNaming::SameName
        );
        assert_eq!(
            from_value::<ProxyNaming>(json!("proxySuffix")).unwrap(),
            ProxyNaming::ProxySuffix
        );
        let item: ProxyMove = from_value(json!({ "from": "a", "to": "b" })).unwrap();
        let skipped = [
            ProxySkipReason::NoOriginal,
            ProxySkipReason::AmbiguousOriginal,
            ProxySkipReason::CaptureTimeMismatch,
            ProxySkipReason::TargetExists,
            ProxySkipReason::CameraCard,
            ProxySkipReason::Unreadable,
        ];
        assert_eq!(
            to_value(skipped).unwrap(),
            json!([
                "noOriginal",
                "ambiguousOriginal",
                "captureTimeMismatch",
                "targetExists",
                "cameraCard",
                "unreadable"
            ])
        );
        let plan = ProxyLayoutPlan {
            moves: vec![item],
            already_organized: 2,
            skipped: vec![ProxySkip {
                path: "c".to_string(),
                reason: ProxySkipReason::NoOriginal,
            }],
        };
        assert_eq!(
            to_value(plan).unwrap(),
            json!({
                "moves": [{ "from": "a", "to": "b" }],
                "alreadyOrganized": 2,
                "skipped": [{ "path": "c", "reason": "noOriginal" }]
            })
        );
        let result = ProxyLayoutResult {
            moved: 1,
            changed_since_preview: 3,
            failures: vec![ProxyMoveFailure {
                path: "d".to_string(),
                error: "e".to_string(),
            }],
        };
        assert_eq!(
            to_value(result).unwrap(),
            json!({
                "moved": 1,
                "changedSincePreview": 3,
                "failures": [{ "path": "d", "error": "e" }]
            })
        );
    }
}
