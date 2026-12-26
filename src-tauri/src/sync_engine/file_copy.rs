//! 타깃 파일 쓰기. 같은 폴더의 임시 파일에 다 쓴 뒤 최종 이름으로 바꾼다 (ADR-0044).

use super::engine::reject_symlink_destination_under_root;
use anyhow::{Context, Result};
use std::ffi::OsStr;
use std::fs::Permissions;
use std::hash::Hasher;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use tokio::fs;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const PARTIAL_COPY_PREFIX: &str = ".syncwatcher-partial-";

/// 강제 종료나 볼륨 분리로 남은 임시 파일인지. `._`는 확장 속성을 지원하지 않는 볼륨에서
/// macOS가 만드는 짝 파일이다.
pub(super) fn is_partial_copy_name(name: &OsStr) -> bool {
    let name = name.as_bytes();
    name.strip_prefix(b"._")
        .unwrap_or(name)
        .starts_with(PARTIAL_COPY_PREFIX.as_bytes())
}

pub(crate) struct CopyIntoPlaceOptions {
    pub preserve_permissions: bool,
    pub preserve_times: bool,
    pub verify: bool,
}

/// 내용은 제자리에 놓였지만 속성을 옮기지 못했을 수 있다. 실패로 볼지는 호출자가 정한다.
#[must_use]
pub(crate) struct CopiedAttributes {
    pub permissions: std::io::Result<()>,
    pub times: std::io::Result<()>,
}

pub(super) async fn checksum_file(path: &Path) -> Result<String> {
    use twox_hash::XxHash64;

    let mut file = fs::File::open(path)
        .await
        .with_context(|| format!("Failed to open file for checksum: {:?}", path))?;
    let mut hasher = XxHash64::with_seed(0);
    let mut buffer = [0u8; 8192];

    loop {
        let n = file.read(&mut buffer).await?;
        if n == 0 {
            break;
        }
        hasher.write(&buffer[..n]);
    }

    Ok(format!("{:x}", hasher.finish()))
}

/// 이름을 바꾸기 전까지 `target`은 그대로다. 취소는 이 future를 버리는 방식이므로, 임시 파일은
/// 오류 분기가 아니라 `TempPath`의 drop이 지운다.
pub(crate) async fn copy_file_into_place(
    target_root: &Path,
    source: &Path,
    target: &Path,
    options: CopyIntoPlaceOptions,
    mut on_progress: impl FnMut(u64),
) -> Result<CopiedAttributes> {
    reject_symlink_destination_under_root(target_root, target).await?;
    let parent = target
        .parent()
        .with_context(|| format!("Target path '{}' has no parent folder", target.display()))?;
    fs::create_dir_all(parent).await?;
    reject_symlink_destination_under_root(target_root, target).await?;

    let existing = match fs::symlink_metadata(target).await {
        // 잠긴 파일은 마지막 이름 바꾸기에서야 거부되므로, 전체를 복사하기 전에 멈춘다.
        Ok(meta) if is_locked(&meta) => {
            anyhow::bail!("Target file '{}' is locked", target.display())
        }
        Ok(meta) if meta.is_file() => Some(meta),
        Ok(_) => anyhow::bail!(
            "Target path '{}' exists but is not a regular file",
            target.display()
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };

    let mut source_file = fs::File::open(source)
        .await
        .map_err(|error| anyhow::anyhow!("Failed to open source file: {error}"))?;
    // 복사 도중 소스가 바뀌면 다음 비교에서 소스가 더 새롭게 보이도록, 읽기 전의 시각을 쓴다.
    let source_meta = source_file.metadata().await?;

    let final_permissions = if options.preserve_permissions {
        Some(source_meta.permissions())
    } else {
        existing.as_ref().map(|meta| meta.permissions())
    };
    // 권한을 나중에 맞출 파일은 복사하는 동안 다른 사용자가 읽지 못하게 만든다.
    let initial_mode = if final_permissions.is_some() {
        0o600
    } else {
        0o666
    };

    // 동기 호출이어야 한다. 만드는 도중에 취소되어 주인 없는 파일이 남는 틈이 없어진다.
    let (partial_file, partial_path) = tempfile::Builder::new()
        .prefix(PARTIAL_COPY_PREFIX)
        .permissions(Permissions::from_mode(initial_mode))
        .tempfile_in(parent)
        .map_err(|error| anyhow::anyhow!("Failed to create temporary copy: {error}"))?
        .into_parts();
    let created_permissions = partial_file.metadata()?.permissions();
    let mut partial_file = fs::File::from_std(partial_file);

    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let n = source_file.read(&mut buffer).await?;
        if n == 0 {
            break;
        }
        partial_file.write_all(&buffer[..n]).await?;
        on_progress(n as u64);
    }
    partial_file.flush().await?;

    if existing.is_some() {
        copy_extended_attributes(target, &partial_path);
        // 정상본을 대신할 내용은 디스크에 닿은 뒤에 이름을 바꾼다. 새 파일은 잃을 이전 본이
        // 없으므로 파일마다 드는 이 비용을 치르지 않는다.
        flush_to_disk(&partial_file).await?;
    }
    drop(partial_file);

    if options.verify && checksum_file(source).await? != checksum_file(&partial_path).await? {
        anyhow::bail!("Verification failed: Checksum mismatch for {target:?}");
    }

    let permissions = match final_permissions {
        // 권한을 흉내만 내는 볼륨은 변경을 거부할 수 있으므로, 이미 같으면 시도하지 않는다.
        Some(permissions) if permissions != created_permissions => {
            fs::set_permissions(&partial_path, permissions).await
        }
        _ => Ok(()),
    };
    let times = if options.preserve_times {
        source_meta.modified().and_then(|modified| {
            filetime::set_file_mtime(
                &partial_path,
                filetime::FileTime::from_system_time(modified),
            )
        })
    } else {
        Ok(())
    };

    reject_symlink_destination_under_root(target_root, target).await?;
    partial_path.persist(target).map_err(|error| {
        anyhow::anyhow!("Failed to move finished copy into place: {}", error.error)
    })?;

    Ok(CopiedAttributes { permissions, times })
}

fn is_locked(meta: &std::fs::Metadata) -> bool {
    use nix::libc::{SF_APPEND, SF_IMMUTABLE, UF_APPEND, UF_IMMUTABLE};
    use std::os::macos::fs::MetadataExt;
    meta.is_file() && meta.st_flags() & (UF_IMMUTABLE | UF_APPEND | SF_IMMUTABLE | SF_APPEND) != 0
}

/// 교체하면 파일이 새로 생기므로 Finder 태그 같은 속성을 옮긴다. 옮기지 못해도 복사는 계속한다.
fn copy_extended_attributes(from: &Path, to: &Path) {
    use nix::libc;
    let (Ok(from), Ok(to)) = (
        std::ffi::CString::new(from.as_os_str().as_bytes()),
        std::ffi::CString::new(to.as_os_str().as_bytes()),
    ) else {
        return;
    };
    // SAFETY: 두 포인터는 호출 동안 살아 있는 NUL 종료 문자열이고, state는 null이 허용된다.
    unsafe {
        libc::copyfile(
            from.as_ptr(),
            to.as_ptr(),
            std::ptr::null_mut(),
            libc::COPYFILE_XATTR | libc::COPYFILE_NOFOLLOW,
        );
    }
}

fn is_full_sync_unsupported(error: &std::io::Error) -> bool {
    use nix::libc::{EINVAL, ENOTSUP, ENOTTY, EOPNOTSUPP};
    matches!(
        error.raw_os_error(),
        Some(ENOTSUP | EOPNOTSUPP | ENOTTY | EINVAL)
    )
}

/// macOS의 `sync_all`은 `F_FULLFSYNC`를 쓰는데, 이를 지원하지 않는 볼륨에서는 `fsync`로 대신한다.
async fn flush_to_disk(file: &fs::File) -> std::io::Result<()> {
    match file.sync_all().await {
        Err(error) if is_full_sync_unsupported(&error) => {}
        // 실제 쓰기 오류는 한 번만 보고될 수 있다. 다시 시도하면 성공으로 보여 불완전한 파일이
        // 정상본을 대신하게 된다.
        result => return result,
    }
    let file = file.try_clone().await?.into_std().await;
    tokio::task::spawn_blocking(move || {
        use std::os::fd::AsRawFd;
        nix::unistd::fsync(file.as_raw_fd()).map_err(std::io::Error::from)
    })
    .await?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_unsupported_errors_fall_back_to_plain_fsync() {
        use nix::libc::{EIO, ENOSPC, ENOTSUP, ENOTTY};
        for code in [ENOTSUP, ENOTTY] {
            let error = std::io::Error::from_raw_os_error(code);
            assert!(is_full_sync_unsupported(&error));
        }
        for code in [EIO, ENOSPC] {
            let error = std::io::Error::from_raw_os_error(code);
            assert!(!is_full_sync_unsupported(&error));
        }
    }

    #[tokio::test]
    async fn locked_target_is_refused_before_copying() -> Result<()> {
        let dir = tempfile::TempDir::new()?;
        let source = dir.path().join("source.bin");
        let root = dir.path().join("target");
        let target = root.join("a.bin");
        std::fs::create_dir(&root)?;
        std::fs::write(&source, b"new")?;
        std::fs::write(&target, b"old")?;
        let chflags = |flag: &str| {
            std::process::Command::new("/usr/bin/chflags")
                .arg(flag)
                .arg(&target)
                .status()
        };
        assert!(chflags("uchg")?.success());

        let mut copied = 0;
        let options = CopyIntoPlaceOptions {
            preserve_permissions: true,
            preserve_times: true,
            verify: false,
        };
        let result =
            copy_file_into_place(&root, &source, &target, options, |bytes| copied += bytes).await;
        assert!(chflags("nouchg")?.success());

        let error = result.err().expect("locked target must be refused");
        assert!(error.to_string().contains("is locked"));
        assert_eq!(copied, 0);
        assert_eq!(std::fs::read(&target)?, b"old");
        assert_eq!(std::fs::read_dir(&root)?.count(), 1);
        Ok(())
    }

    #[tokio::test]
    async fn private_content_is_not_readable_by_others_while_copying() -> Result<()> {
        for preserve_permissions in [true, false] {
            let dir = tempfile::TempDir::new()?;
            let source = dir.path().join("source.bin");
            let root = dir.path().join("target");
            let target = root.join("a.bin");
            std::fs::create_dir(&root)?;
            std::fs::write(&source, b"new")?;
            std::fs::write(&target, b"old")?;
            for path in [&source, &target] {
                std::fs::set_permissions(path, Permissions::from_mode(0o600))?;
            }

            let mut modes = Vec::new();
            let options = CopyIntoPlaceOptions {
                preserve_permissions,
                preserve_times: true,
                verify: false,
            };
            copy_file_into_place(&root, &source, &target, options, |_| {
                for entry in std::fs::read_dir(&root).unwrap() {
                    let mode = entry.unwrap().metadata().unwrap().permissions().mode();
                    modes.push(mode & 0o777);
                }
            })
            .await?
            .permissions?;

            assert_eq!(modes, [0o600, 0o600]);
            assert_eq!(
                std::fs::metadata(&target)?.permissions().mode() & 0o777,
                0o600
            );
        }
        Ok(())
    }
}
