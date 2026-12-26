#[cfg(test)]
mod integration_tests {
    use crate::config_store::{
        apply_sync_task_update, launch_at_login_status_or_default, ConfigStore, NetworkMountRecord,
        NetworkMountScheme, SourceIdentitySnapshot, SourceType, SourceUuidType, SyncTaskRecord,
        UpdateSyncTaskRequest,
    };
    use crate::control_plane::ControlPlaneRequest;
    use crate::distribution::DistributionChannel;
    use crate::logging::{LogEvent, LogManager};
    use crate::mcp_jobs::McpJobRegistry;
    use crate::mcp_stdio::mcp_auth_token_from_args;
    use crate::network_mount::{
        test_fail_next_delete, test_fail_next_store, test_get_secret, test_put_secret,
        test_reset_keychain,
    };
    use crate::recurring::{
        RecurringScheduleHistoryEntry, RecurringScheduleHistoryStatus,
        RecurringScheduleHistoryStore, RecurringScheduleRecord,
    };
    use crate::save_rules;
    use crate::security_scoped::SecurityScopedAccessManager;
    use crate::sync_engine::types::{
        ConflictFileSnapshot, DryRunPhase, DryRunProgress, DryRunSummary, FileDiff, FileDiffKind,
        SyncFileEntry, SyncFileStatus, TargetNewerConflictCandidate, TargetPreflightKind,
    };
    use crate::system_integration::VolumeInfo;
    use crate::watcher::WatcherManager;
    use crate::{
        build_dry_run_artifact, build_runtime_watch_upstreams, build_validated_runtime_tasks,
        can_enqueue_runtime_watch_bootstrap_task, cancel_operation_internal,
        classify_missing_target_path, close_conflict_review_session_internal,
        compute_volume_mount_diff, copy_file_preserve_under_root, create_conflict_review_session,
        create_sync_task_internal, decide_autostart_launch, decide_runtime_auto_unmount,
        delete_sync_task_internal_core, dequeue_runtime_sync_task, emit_dry_run_diff_batch,
        emit_sync_file_batch, emit_task_log_batch_transport, emit_task_log_with_recurring_detail,
        enqueue_runtime_sync_task_internal, enqueue_runtime_watch_bootstrap_tasks,
        ensure_dry_run_artifact_copy_history_matches, ensure_non_overlapping_paths,
        find_orphan_files_internal, find_runtime_orphan_target_conflict_issue,
        find_runtime_task_validation_issue, find_runtime_watch_cycle,
        find_task_source_recommendation, finish_runtime_producer, format_bytes_with_unit,
        get_app_config_dir, get_app_version, handle_volume_watch_event, handle_volume_watch_tick,
        has_autostart_arg, is_auto_unmount_session_disabled_internal, is_runtime_watch_task_active,
        join_paths, load_dry_run_artifact, log_conflict_resolution_failure,
        log_conflict_resolution_success, log_conflict_skip_on_close,
        mark_downstream_watch_tasks_settle_for_target, normalize_uuid_sub_path,
        owner_license_debug_token_from_args, parse_uuid_source_path, patch_sync_task_internal_core,
        persist_patched_sync_task_and_collect_history_warnings, preflight_target_path,
        progress_phase_to_log_category, prune_auto_unmount_session_disabled_tasks,
        read_current_conflict_file_info, record_runtime_validation_issue,
        refresh_uuid_source_identity, remove_runtime_sync_task_state,
        resolve_conflict_items_internal, resolve_runtime_exclude_patterns, resolve_save_rule_by_id,
        resolve_task_run_sources, runtime_desired_watch_sources, runtime_find_watch_task,
        runtime_get_state_internal, runtime_validation_issue_log_message,
        runtime_watch_bootstrap_task_ids, runtime_watch_restart_task_ids,
        runtime_watch_task_needs_restart, select_runtime_dispatch_candidate,
        set_auto_unmount_session_disabled_internal, should_include_check_for_updates_menu,
        should_reconcile_runtime_watchers_for_volume_change,
        snapshot_recurring_schedule_detail_entries, stale_aware_copy_error, sync_dry_run_internal,
        take_runtime_pending_sync_task, unix_now_ms, validate_control_plane_auth,
        validate_dry_run_artifact, validate_legacy_config_store_file_path, validate_runtime_tasks,
        volume_watch_next_tick_delay, AppState, CancelOperationType, ConflictFileInfo,
        ConflictItemStatus, ConflictResolutionAction, ConflictResolutionRequest,
        ConflictReviewSession, ConflictSessionOrigin, DataUnitSystem, DryRunDiffBatchEvent,
        DryRunLiveState, KeychainCredentialAction, RuntimeActiveProducer,
        RuntimeAutoUnmountDecision, RuntimeExclusionSet, RuntimeProducerKind,
        RuntimeSyncEnqueueResult, RuntimeSyncTask, RuntimeTaskValidationCode,
        RuntimeTaskValidationIssue, SyncEventOrigin, SyncFileBatchEvent, SyncLiveState, SyncOrigin,
        TargetNewerConflictItem, TaskLogBatchSubscription, VolumeEmitDebounceState,
        DRY_RUN_ARTIFACT_STALE_ERROR,
    };
    use crate::{
        ConflictReviewContext, DryRunArtifactContext, DryRunRequest, RuntimeDispatchContext,
    };
    use serde::de::DeserializeOwned;
    use std::collections::{HashMap, HashSet, VecDeque};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::mpsc::{sync_channel, Receiver};
    use std::sync::{Arc, Mutex as StdMutex, OnceLock};
    use std::time::{Duration, Instant};
    use tauri::ipc::{Channel, InvokeResponseBody};
    use tauri::test::{mock_builder, mock_context, noop_assets};
    use tauri::Listener;
    use tauri::Manager;
    use tempfile::tempdir;
    use tokio::sync::{Mutex, Notify, RwLock};
    use tokio_util::sync::CancellationToken;

    static TEMP_CONFIG_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

    async fn keychain_test_guard() -> tokio::sync::MutexGuard<'static, ()> {
        static GUARD: OnceLock<Mutex<()>> = OnceLock::new();
        GUARD.get_or_init(|| Mutex::new(())).lock().await
    }

    #[tokio::test(flavor = "current_thread")]
    async fn keychain_test_guard_waits_without_blocking_runtime() {
        let guard = keychain_test_guard().await;
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (acquired_tx, mut acquired_rx) = tokio::sync::oneshot::channel();
        let waiter = tokio::spawn(async move {
            started_tx.send(()).expect("signal waiter start");
            let _guard = keychain_test_guard().await;
            acquired_tx.send(()).expect("signal lock acquisition");
        });
        started_rx.await.expect("waiter should start");
        tokio::task::yield_now().await;
        assert!(matches!(
            acquired_rx.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        ));
        drop(guard);
        tokio::time::timeout(Duration::from_secs(2), waiter)
            .await
            .expect("waiter must resume after the guard is released")
            .expect("waiter must finish");
        acquired_rx.await.expect("waiter should acquire the lock");
    }

    fn temp_config_dir() -> PathBuf {
        let seq = TEMP_CONFIG_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "syncwatcher-lib-tests-{}-{seq}",
            std::process::id()
        ))
    }

    fn build_runtime_task(id: &str, source: &str, watch_mode: bool) -> RuntimeSyncTask {
        RuntimeSyncTask {
            id: id.to_string(),
            name: format!("task-{id}"),
            source: source.to_string(),
            extra_sources: Vec::new(),
            target: "/tmp/target".to_string(),
            checksum_mode: false,
            watch_mode,
            auto_unmount: false,
            verify_after_copy: true,
            exclusion_sets: Vec::new(),
            save_rule_id: None,
        }
    }

    #[test]
    fn check_for_updates_menu_is_hidden_for_app_store_channel() {
        assert!(should_include_check_for_updates_menu(
            DistributionChannel::Github
        ));
        assert!(!should_include_check_for_updates_menu(
            DistributionChannel::AppStore
        ));
    }

    #[test]
    fn legacy_config_store_file_path_rejects_sibling_prefix() {
        let root = tempdir().expect("temp dir should create");
        let store = ConfigStore::from_config_dir(root.path().join("config"));
        let allowed = store.settings_file_path();
        assert!(validate_legacy_config_store_file_path(&allowed, &store).is_ok());

        let sibling = root.path().join("config-sibling").join("settings.yaml");
        let error = validate_legacy_config_store_file_path(&sibling, &store)
            .expect_err("sibling config prefix should be denied");
        assert!(error.contains("not a managed config store file"));
    }

    #[test]
    fn legacy_config_store_file_path_rejects_parent_components() {
        let root = tempdir().expect("temp dir should create");
        let store = ConfigStore::from_config_dir(root.path().join("config"));
        let escaped = store.config_dir().join("..").join("settings.yaml");

        let error = validate_legacy_config_store_file_path(&escaped, &store)
            .expect_err("parent components should be denied");
        assert!(error.contains("parent-directory"));
    }

    #[tokio::test]
    async fn get_app_config_dir_returns_managed_config_store_dir() {
        let root = tempdir().expect("temp dir should create");
        let config_dir = root.path().join("custom-config");
        let app = mock_builder()
            .manage(build_app_state_with_config_dir(config_dir.clone()))
            .build(mock_context(noop_assets()))
            .expect("mock app should build");

        let actual = get_app_config_dir(app.state::<AppState>())
            .await
            .expect("config dir should resolve");

        assert_eq!(PathBuf::from(actual), config_dir);
        assert!(config_dir.is_dir());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn conflict_copy_rejects_target_symlink() {
        let source_root = tempdir().expect("source temp dir should create");
        let target_root = tempdir().expect("target temp dir should create");
        let outside_root = tempdir().expect("outside temp dir should create");
        let source = source_root.path().join("source.txt");
        let target = target_root.path().join("target.txt");
        let outside = outside_root.path().join("outside.txt");

        std::fs::write(&source, "safe content").expect("source should write");
        std::fs::write(&outside, "outside original").expect("outside should write");
        std::os::unix::fs::symlink(&outside, &target).expect("target symlink should create");

        let error = copy_file_preserve_under_root(&source, target_root.path(), &target)
            .await
            .expect_err("target symlink should be rejected");
        assert!(error.contains("Refusing to write through symlink"));
        assert_eq!(
            std::fs::read_to_string(&outside).expect("outside should remain readable"),
            "outside original"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn conflict_copy_rejects_parent_symlink_under_target_root() {
        let source_root = tempdir().expect("source temp dir should create");
        let target_root = tempdir().expect("target temp dir should create");
        let outside_root = tempdir().expect("outside temp dir should create");
        let source = source_root.path().join("source.txt");
        let parent_link = target_root.path().join("linked-parent");
        let target = parent_link.join("target.txt");
        let outside = outside_root.path().join("target.txt");

        std::fs::write(&source, "safe content").expect("source should write");
        std::fs::write(&outside, "outside original").expect("outside should write");
        std::os::unix::fs::symlink(outside_root.path(), &parent_link)
            .expect("parent symlink should create");

        let error = copy_file_preserve_under_root(&source, target_root.path(), &target)
            .await
            .expect_err("parent symlink should be rejected");
        assert!(error.contains("Refusing to write through symlink"));
        assert_eq!(
            std::fs::read_to_string(&outside).expect("outside should remain readable"),
            "outside original"
        );
    }

    #[tokio::test]
    async fn interrupted_conflict_copy_keeps_the_existing_target() {
        let source_root = tempdir().expect("source temp dir should create");
        let target_root = tempdir().expect("target temp dir should create");
        let source = source_root.path().join("clip.bin");
        let target = target_root.path().join("clip.bin");
        std::fs::write(&source, vec![7u8; 32 * 1024 * 1024]).expect("source should write");
        std::fs::write(&target, "good backup").expect("target should write");

        {
            let copy = copy_file_preserve_under_root(&source, target_root.path(), &target);
            tokio::pin!(copy);
            // 복사가 실제로 쓰기 시작한 뒤에 future를 버린다.
            loop {
                tokio::select! {
                    biased;
                    result = &mut copy => panic!("copy finished before interruption: {result:?}"),
                    _ = tokio::time::sleep(std::time::Duration::from_millis(1)) => {}
                }
                let started = std::fs::read_dir(target_root.path())
                    .expect("target should list")
                    .filter_map(|entry| entry.ok()?.metadata().ok())
                    .any(|meta| meta.len() > 64 * 1024);
                if started {
                    break;
                }
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;

        assert_eq!(
            std::fs::read(&target).expect("target should read"),
            b"good backup"
        );
        assert_eq!(
            std::fs::read_dir(target_root.path())
                .expect("target should list")
                .count(),
            1
        );

        copy_file_preserve_under_root(&source, target_root.path(), &target)
            .await
            .expect("uninterrupted copy should succeed");
        assert_eq!(
            std::fs::metadata(&target).expect("target metadata").len(),
            32 * 1024 * 1024
        );
    }

    fn build_network_mount() -> NetworkMountRecord {
        build_network_mount_with_credentials("smb://nas.local/share", Some("backup-user"))
    }

    fn build_network_mount_with_credentials(
        remount_url: &str,
        username: Option<&str>,
    ) -> NetworkMountRecord {
        NetworkMountRecord {
            scheme: NetworkMountScheme::Smb,
            remount_url: remount_url.to_string(),
            username: username.map(ToString::to_string),
            mount_root_path: "/Volumes/share".to_string(),
            relative_path_from_mount_root: ".".to_string(),
            enabled: true,
        }
    }

    fn build_runtime_task_with_paths(
        id: &str,
        source: &str,
        target: &str,
        watch_mode: bool,
    ) -> RuntimeSyncTask {
        RuntimeSyncTask {
            id: id.to_string(),
            name: format!("task-{id}"),
            source: source.to_string(),
            extra_sources: Vec::new(),
            target: target.to_string(),
            checksum_mode: false,
            watch_mode,
            auto_unmount: false,
            verify_after_copy: true,
            exclusion_sets: Vec::new(),
            save_rule_id: None,
        }
    }

    fn build_dry_run_progress(
        phase: DryRunPhase,
        message: &str,
        current: u64,
        total: u64,
        summary: DryRunSummary,
    ) -> DryRunProgress {
        DryRunProgress {
            phase,
            message: message.to_string(),
            current,
            total,
            processed_bytes: summary.bytes_to_copy,
            total_bytes: summary.bytes_to_copy,
            summary,
        }
    }

    fn build_uuid_task(
        id: &str,
        source_uuid_type: SourceUuidType,
        source_uuid: &str,
        source_sub_path: &str,
        source_identity: Option<SourceIdentitySnapshot>,
    ) -> SyncTaskRecord {
        let token = match source_uuid_type {
            SourceUuidType::Disk => "DISK_UUID",
            SourceUuidType::Volume => "VOLUME_UUID",
            SourceUuidType::SdCard => "SD_CARD_CID",
        };
        SyncTaskRecord {
            id: id.to_string(),
            name: format!("task-{id}"),
            source: format!(
                "[{token}:{source_uuid}]{}",
                normalize_uuid_sub_path(source_sub_path).unwrap()
            ),
            target: "/tmp/target".to_string(),
            source_bookmark: None,
            source_network_mount: None,
            target_bookmark: None,
            target_network_mount: None,
            checksum_mode: false,
            verify_after_copy: true,
            exclusion_sets: Vec::new(),
            watch_mode: false,
            auto_unmount: false,
            source_type: Some(SourceType::Uuid),
            source_uuid: Some(source_uuid.to_string()),
            source_uuid_type: Some(source_uuid_type),
            source_sub_path: Some(normalize_uuid_sub_path(source_sub_path).unwrap()),
            source_identity,
            recurring_schedules: Vec::new(),
            save_rule_id: None,
            extra_sources: Default::default(),
            skip_previously_copied: false,
        }
    }

    fn build_volume(name: &str, mount_point: &str) -> VolumeInfo {
        VolumeInfo {
            name: name.to_string(),
            path: PathBuf::from(mount_point),
            mount_point: PathBuf::from(mount_point),
            total_bytes: Some(256),
            available_bytes: Some(128),
            is_network: false,
            is_removable: true,
            volume_uuid: None,
            disk_uuid: None,
            device_serial: None,
            media_uuid: None,
            device_guid: None,
            transport_serial: None,
            bus_protocol: None,
            filesystem_name: None,
            sd_card_cid: None,
        }
    }

    fn build_app_state() -> AppState {
        build_app_state_with_config_dir(temp_config_dir())
    }

    fn build_app_state_with_config_dir(config_dir: PathBuf) -> AppState {
        AppState {
            config_store: Arc::new(ConfigStore::from_config_dir(config_dir)),
            log_manager: Arc::new(LogManager::new(100)),
            task_log_batch_subscriptions: Arc::new(StdMutex::new(HashMap::new())),
            task_log_batch_subscription_seq: Arc::new(AtomicU64::new(0)),
            cancel_tokens: Arc::new(RwLock::new(HashMap::new())),
            dry_run_cancel_tokens: Arc::new(RwLock::new(HashMap::new())),
            dry_running_tasks: Arc::new(RwLock::new(HashSet::new())),
            dry_run_artifacts: Arc::new(RwLock::new(HashMap::new())),
            watcher_manager: Arc::new(RwLock::new(WatcherManager::new())),
            runtime_config: Arc::new(RwLock::new(Default::default())),
            syncing_tasks: Arc::new(RwLock::new(HashSet::new())),
            runtime_sync_queue: Arc::new(RwLock::new(VecDeque::new())),
            queued_sync_tasks: Arc::new(RwLock::new(HashSet::new())),
            runtime_pending_sync_tasks: Arc::new(RwLock::new(HashSet::new())),
            runtime_dispatcher_running: Arc::new(Mutex::new(false)),
            runtime_dispatcher_wakeup: Arc::new(Notify::new()),
            runtime_sync_slot_released: Arc::new(Notify::new()),
            tray_activity_wakeup: Arc::new(Notify::new()),
            runtime_chain_settle_until: Arc::new(RwLock::new(HashMap::new())),
            runtime_active_producers: Arc::new(RwLock::new(HashMap::new())),
            runtime_initial_watch_bootstrapped: Arc::new(AtomicBool::new(false)),
            runtime_config_apply_lock: Arc::new(Mutex::new(())),
            runtime_watch_sources: Arc::new(RwLock::new(HashMap::new())),
            auto_unmount_session_disabled_tasks: Arc::new(RwLock::new(HashSet::new())),
            conflict_review_sessions: Arc::new(RwLock::new(HashMap::new())),
            conflict_review_seq: Arc::new(AtomicU64::new(0)),
            active_task_operations: Arc::new(RwLock::new(HashMap::new())),
            recurring_schedule_history_store: Arc::new(RecurringScheduleHistoryStore::new(
                temp_config_dir(),
            )),
            recurring_scheduler_wakeup: Arc::new(Notify::new()),
            control_plane_handle: Arc::new(Mutex::new(None)),
            mcp_jobs: Arc::new(McpJobRegistry::new()),
            mcp_job_seq: Arc::new(AtomicU64::new(0)),
            security_scoped_access_manager: Arc::new(SecurityScopedAccessManager::default()),
            copy_history_store: Arc::new(crate::copy_history::CopyHistoryStore::new(
                temp_config_dir(),
            )),
        }
    }

    fn build_managed_mock_app() -> tauri::App<tauri::test::MockRuntime> {
        mock_builder()
            .manage(build_app_state())
            .build(mock_context(noop_assets()))
            .expect("mock app should build")
    }

    fn decode_channel_payload<T: DeserializeOwned>(body: InvokeResponseBody) -> T {
        match body {
            InvokeResponseBody::Json(json) => {
                serde_json::from_str(&json).expect("channel payload should deserialize")
            }
            InvokeResponseBody::Raw(_) => panic!("expected JSON channel payload"),
        }
    }

    fn build_channel_receiver<T: DeserializeOwned + Send + 'static>() -> (Channel<T>, Receiver<T>) {
        let (tx, rx) = sync_channel(1);
        let channel = Channel::new(move |body| {
            tx.send(decode_channel_payload::<T>(body))
                .expect("channel payload should be received");
            Ok(())
        });
        (channel, rx)
    }

    fn listen_for_named_event<T: DeserializeOwned + Send + 'static, R: tauri::Runtime>(
        app: &tauri::AppHandle<R>,
        event_name: &str,
    ) -> Receiver<T> {
        let (tx, rx) = sync_channel(8);
        let event_name = event_name.to_string();
        app.listen_any(event_name, move |event| {
            let payload = serde_json::from_str::<T>(event.payload())
                .expect("event payload should deserialize");
            tx.send(payload).expect("event payload should be received");
        });
        rx
    }

    fn build_conflict_item(relative_path: &str) -> TargetNewerConflictItem {
        TargetNewerConflictItem {
            id: "item-1".to_string(),
            relative_path: relative_path.to_string(),
            source_path: format!("/tmp/source/{relative_path}"),
            target_path: format!("/tmp/target/{relative_path}"),
            source: ConflictFileInfo {
                size: 16,
                modified_unix_ms: Some(100),
                created_unix_ms: Some(90),
            },
            target: ConflictFileInfo {
                size: 8,
                modified_unix_ms: Some(110),
                created_unix_ms: Some(80),
            },
            status: ConflictItemStatus::Pending,
            note: None,
            resolved_at_unix_ms: None,
        }
    }

    fn build_conflict_candidate(
        relative_path: &str,
        source_path: &str,
        target_path: &str,
        source_size: u64,
        target_size: u64,
    ) -> TargetNewerConflictCandidate {
        TargetNewerConflictCandidate {
            path: PathBuf::from(relative_path),
            source_path: PathBuf::from(source_path),
            target_path: PathBuf::from(target_path),
            target_relative_path: None,
            source: ConflictFileSnapshot {
                size: source_size,
                modified_unix_ms: Some(200),
                created_unix_ms: Some(190),
            },
            target: ConflictFileSnapshot {
                size: target_size,
                modified_unix_ms: Some(300),
                created_unix_ms: Some(180),
            },
        }
    }

    fn build_conflict_session(
        session_id: &str,
        task_id: &str,
        task_name: &str,
        source_root: &Path,
        target_root: &Path,
        items: Vec<TargetNewerConflictItem>,
    ) -> ConflictReviewSession {
        ConflictReviewSession {
            id: session_id.to_string(),
            task_id: task_id.to_string(),
            task_name: task_name.to_string(),
            source_root: source_root.display().to_string(),
            target_root: target_root.display().to_string(),
            origin: ConflictSessionOrigin::Manual,
            created_at_unix_ms: unix_now_ms(),
            items,
        }
    }

    fn listen_for_task_log_event<R: tauri::Runtime>(
        app: &tauri::AppHandle<R>,
    ) -> Receiver<LogEvent> {
        let (tx, rx) = sync_channel(1);
        app.listen_any("new-log-task", move |event| {
            let log_event = serde_json::from_str::<LogEvent>(event.payload())
                .expect("new-log-task payload should deserialize");
            tx.send(log_event)
                .expect("new-log-task payload should be received");
        });
        rx
    }

    async fn build_conflict_item_with_paths(
        item_id: &str,
        relative_path: &str,
        source_path: &Path,
        target_path: &Path,
    ) -> TargetNewerConflictItem {
        TargetNewerConflictItem {
            id: item_id.to_string(),
            relative_path: relative_path.to_string(),
            source_path: source_path.display().to_string(),
            target_path: target_path.display().to_string(),
            source: read_current_conflict_file_info(source_path)
                .await
                .expect("source metadata should exist"),
            target: read_current_conflict_file_info(target_path)
                .await
                .expect("target metadata should exist"),
            status: ConflictItemStatus::Pending,
            note: None,
            resolved_at_unix_ms: None,
        }
    }

    #[tokio::test]
    async fn test_is_runtime_watch_task_active_requires_manager_and_source_tracking() {
        let state = build_app_state();

        {
            let mut sources = state.runtime_watch_sources.write().await;
            sources.insert("task-1".to_string(), "/tmp/source".to_string());
        }

        assert!(!is_runtime_watch_task_active("task-1", &state).await);
    }

    #[test]
    fn test_get_app_version_command() {
        // Test that get_app_version returns the version from Cargo.toml
        let version = get_app_version();

        // Version should be in format "x.y.z"
        assert!(version.contains('.'));

        // Version should not be empty
        assert!(!version.is_empty());

        // Verify version can be parsed as a valid semantic version
        let major: u32 = version.split('.').next().unwrap().parse().unwrap_or(0);
        assert!(major < 100); // Reasonable upper bound for major version
    }

    #[test]
    fn test_join_paths_command() {
        // Test path joining logic - using tokio runtime for async
        let rt = tokio::runtime::Runtime::new().unwrap();
        let result = rt.block_on(join_paths("/base".to_string(), "subdir".to_string()));

        assert!(result.is_ok());
        let joined = result.unwrap();

        assert!(joined.contains("subdir"));
        assert!(!joined.contains(".."));
    }

    #[test]
    fn test_join_paths_handles_basic_cases() {
        // Test that basic path joining works
        let rt = tokio::runtime::Runtime::new().unwrap();
        let result = rt.block_on(join_paths("test".to_string(), "file.txt".to_string()));

        assert!(result.is_ok());
        let joined = result.unwrap();
        assert!(joined.ends_with("file.txt"));
    }

    #[test]
    fn copy_history_is_cleared_only_when_target_changes() {
        let state = build_app_state();
        let key = crate::copy_history::CopyHistoryKey {
            name: "DSC00001.ARW".to_string(),
            size: 9,
            captured: "mtime:1".to_string(),
        };
        let mut task = build_uuid_task("task-1", SourceUuidType::Disk, "uuid-1", "/DCIM", None);
        let target_dir = tempdir().expect("target dir");
        task.target = target_dir.path().to_string_lossy().into_owned();
        let previous_target = task.target.clone();
        let seed = |state: &AppState| {
            let ledger =
                crate::copy_history::CopyHistoryLedger::for_target(previous_target.clone(), []);
            ledger.insert(key.clone());
            state
                .copy_history_store
                .save_if_dirty("task-1", &ledger)
                .unwrap();
        };

        seed(&state);
        crate::clear_copy_history_if_target_changed(&task, Some(&previous_target), &state).unwrap();
        crate::clear_copy_history_if_target_changed(&task, None, &state).unwrap();
        let load = |state: &AppState| {
            state
                .copy_history_store
                .load("task-1", &previous_target, Path::new(&previous_target))
                .unwrap()
        };
        assert!(load(&state).contains(&key));

        task.target = format!("{previous_target}-new-drive");
        crate::clear_copy_history_if_target_changed(&task, Some(&previous_target), &state).unwrap();
        assert!(load(&state).is_empty());
    }

    #[tokio::test]
    async fn rejected_target_change_keeps_copy_history() {
        let state = build_app_state();
        let base = tempdir().expect("tempdir should be created");
        let source = base.path().join("source");
        let target = base.path().join("A");
        std::fs::create_dir_all(&source).expect("source dir");
        std::fs::create_dir_all(&target).expect("target dir");
        let target_str = target.to_string_lossy().into_owned();
        let task = SyncTaskRecord {
            id: "task-history-patch".to_string(),
            name: "Task".to_string(),
            source: source.to_string_lossy().into_owned(),
            source_bookmark: None,
            source_network_mount: None,
            target: target_str.clone(),
            target_bookmark: None,
            target_network_mount: None,
            checksum_mode: false,
            verify_after_copy: false,
            exclusion_sets: Vec::new(),
            watch_mode: false,
            auto_unmount: false,
            source_type: Some(SourceType::Path),
            source_uuid: None,
            source_uuid_type: None,
            source_sub_path: None,
            source_identity: None,
            recurring_schedules: Vec::new(),
            save_rule_id: None,
            extra_sources: Default::default(),
            skip_previously_copied: true,
        };
        state
            .config_store
            .save_tasks(&[task])
            .expect("task should save");
        let key = crate::copy_history::CopyHistoryKey {
            name: "DSC00001.ARW".to_string(),
            size: 10,
            captured: "mtime:1".to_string(),
        };
        let ledger = state
            .copy_history_store
            .load("task-history-patch", &target_str, &target)
            .expect("load");
        ledger.insert(key.clone());
        state
            .copy_history_store
            .save_if_dirty("task-history-patch", &ledger)
            .expect("save");
        let load = || {
            state
                .copy_history_store
                .load("task-history-patch", &target_str, &target)
                .expect("load")
        };

        // 소스 안쪽을 타깃으로 바꾸려는 편집은 검증에서 거절된다. 기록은 그대로여야 한다.
        patch_sync_task_internal_core(
            UpdateSyncTaskRequest {
                task_id: "task-history-patch".to_string(),
                target: Some(source.join("inside").to_string_lossy().into_owned()),
                ..Default::default()
            },
            None,
            None,
            &state,
        )
        .await
        .expect_err("overlapping target should be rejected");
        assert!(load().contains(&key));

        // 받아들여진 타깃 변경은 기록을 지운다.
        let other = base.path().join("B");
        std::fs::create_dir_all(&other).expect("other dir");
        patch_sync_task_internal_core(
            UpdateSyncTaskRequest {
                task_id: "task-history-patch".to_string(),
                target: Some(other.to_string_lossy().into_owned()),
                ..Default::default()
            },
            None,
            None,
            &state,
        )
        .await
        .expect("target change should save");
        assert!(load().is_empty());
    }

    #[test]
    fn test_app_state_initialization() {
        // Test that AppState can be created
        let state = build_app_state();

        // Verify log_manager is accessible by checking logs count
        let logs = state.log_manager.get_logs(None);
        assert_eq!(logs.len(), 0);
    }

    #[test]
    fn test_log_conflict_resolution_success_records_task_log() {
        let state = build_app_state();
        let item = build_conflict_item("photos/a.jpg");

        log_conflict_resolution_success(
            &state,
            Option::<&tauri::AppHandle>::None,
            "task-1",
            "session-1",
            &item,
            &ConflictResolutionAction::RenameThenCopy,
            Some(
                "Renamed existing target to '/tmp/target/photos/a_20260328_120000_ABC.jpg' and copied source file.",
            ),
        );

        let logs = state.log_manager.get_logs(Some("task-1".to_string()));
        assert_eq!(logs.len(), 1);
        assert_eq!(logs[0].level, "success");
        assert_eq!(logs[0].category, crate::logging::LogCategory::Other);
        assert!(logs[0].message.contains(
            "Conflict review [session-1] renamed target then copied source: photos/a.jpg"
        ));
        assert!(logs[0]
            .message
            .contains("Renamed existing target to '/tmp/target/photos/a_20260328_120000_ABC.jpg'"));
    }

    #[test]
    fn test_log_conflict_resolution_failure_records_task_log() {
        let state = build_app_state();
        let item = build_conflict_item("photos/b.jpg");

        log_conflict_resolution_failure(
            &state,
            Option::<&tauri::AppHandle>::None,
            "task-2",
            "session-2",
            &item,
            &ConflictResolutionAction::ForceCopy,
            "Permission denied",
        );

        let logs = state.log_manager.get_logs(Some("task-2".to_string()));
        assert_eq!(logs.len(), 1);
        assert_eq!(logs[0].level, "error");
        assert!(logs[0].message.contains(
            "Conflict review [session-2] failed to force copy source over target: photos/b.jpg"
        ));
        assert!(logs[0].message.contains("Permission denied"));
    }

    #[test]
    fn test_log_conflict_skip_on_close_records_task_log() {
        let state = build_app_state();
        let item = build_conflict_item("photos/c.jpg");

        log_conflict_skip_on_close(
            &state,
            Option::<&tauri::AppHandle>::None,
            "task-3",
            "session-3",
            &item,
        );

        let logs = state.log_manager.get_logs(Some("task-3".to_string()));
        assert_eq!(logs.len(), 1);
        assert_eq!(logs[0].level, "warning");
        assert!(logs[0]
            .message
            .contains("Conflict review [session-3] skipped pending item on close: photos/c.jpg"));
    }

    #[test]
    fn test_log_conflict_resolution_success_emits_task_log_event() {
        let state = build_app_state();
        let item = build_conflict_item("photos/a.jpg");
        let app = tauri::test::mock_app();
        let app_handle = app.handle().clone();
        let rx = listen_for_task_log_event(&app_handle);

        log_conflict_resolution_success(
            &state,
            Some(&app_handle),
            "task-success-event",
            "session-success-event",
            &item,
            &ConflictResolutionAction::RenameThenCopy,
            Some("Renamed existing target and copied source file."),
        );

        let event = rx
            .recv_timeout(Duration::from_secs(1))
            .expect("expected new-log-task event");
        assert_eq!(event.task_id.as_deref(), Some("task-success-event"));
        assert_eq!(event.entry.level, "success");
        assert_eq!(event.entry.category, crate::logging::LogCategory::Other);
        assert!(event.entry.message.contains(
            "Conflict review [session-success-event] renamed target then copied source: photos/a.jpg"
        ));
    }

    #[test]
    fn test_log_conflict_resolution_failure_emits_task_log_event() {
        let state = build_app_state();
        let item = build_conflict_item("photos/b.jpg");
        let app = tauri::test::mock_app();
        let app_handle = app.handle().clone();
        let rx = listen_for_task_log_event(&app_handle);

        log_conflict_resolution_failure(
            &state,
            Some(&app_handle),
            "task-failure-event",
            "session-failure-event",
            &item,
            &ConflictResolutionAction::ForceCopy,
            "Permission denied",
        );

        let event = rx
            .recv_timeout(Duration::from_secs(1))
            .expect("expected new-log-task event");
        assert_eq!(event.task_id.as_deref(), Some("task-failure-event"));
        assert_eq!(event.entry.level, "error");
        assert_eq!(event.entry.category, crate::logging::LogCategory::Other);
        assert!(event.entry.message.contains(
            "Conflict review [session-failure-event] failed to force copy source over target: photos/b.jpg"
        ));
        assert!(event.entry.message.contains("Permission denied"));
    }

    #[test]
    fn test_log_conflict_skip_on_close_emits_task_log_event() {
        let state = build_app_state();
        let item = build_conflict_item("photos/c.jpg");
        let app = tauri::test::mock_app();
        let app_handle = app.handle().clone();
        let rx = listen_for_task_log_event(&app_handle);

        log_conflict_skip_on_close(
            &state,
            Some(&app_handle),
            "task-skip-event",
            "session-skip-event",
            &item,
        );

        let event = rx
            .recv_timeout(Duration::from_secs(1))
            .expect("expected new-log-task event");
        assert_eq!(event.task_id.as_deref(), Some("task-skip-event"));
        assert_eq!(event.entry.level, "warning");
        assert_eq!(event.entry.category, crate::logging::LogCategory::Other);
        assert!(event.entry.message.contains(
            "Conflict review [session-skip-event] skipped pending item on close: photos/c.jpg"
        ));
    }

    #[tokio::test]
    async fn test_background_conflicts_present_review_and_reuse_window() {
        for origin in [SyncOrigin::Watch, SyncOrigin::Scheduled] {
            let state = build_app_state();
            let app = tauri::test::mock_app();
            let app_handle = app.handle();
            let candidate = build_conflict_candidate(
                "photo.jpg",
                "/tmp/source/photo.jpg",
                "/tmp/target/photo.jpg",
                30,
                15,
            );
            let create = || {
                create_conflict_review_session(
                    ConflictReviewContext {
                        task_id: "task-attention",
                        task_name: "Task Attention",
                        source_root: Path::new("/tmp/source"),
                        target_root: Path::new("/tmp/target"),
                        candidates: std::slice::from_ref(&candidate),
                        origin,
                    },
                    &state,
                    app_handle,
                )
            };
            let session_id = create().await.expect("session must be retained");
            let window = app_handle
                .get_webview_window("conflict-review")
                .expect("background conflict must open review");
            assert!(window.is_visible().unwrap());
            let opened_rx = listen_for_named_event::<serde_json::Value, _>(
                app_handle,
                "conflict-review-open-session",
            );
            window.hide().unwrap();
            assert_eq!(create().await.as_deref(), Some(session_id.as_str()));
            assert!(window.is_visible().unwrap());
            assert_eq!(
                opened_rx.recv_timeout(Duration::from_secs(1)).unwrap()["sessionId"],
                session_id
            );
            assert_eq!(app_handle.webview_windows().len(), 1);
        }
    }

    #[tokio::test]
    async fn test_manual_or_empty_conflicts_do_not_auto_open_review() {
        for origin in [SyncOrigin::Manual, SyncOrigin::Watch, SyncOrigin::Scheduled] {
            let state = build_app_state();
            let app = tauri::test::mock_app();
            assert!(create_conflict_review_session(
                ConflictReviewContext {
                    task_id: "task-attention",
                    task_name: "Task Attention",
                    source_root: Path::new("/tmp/source"),
                    target_root: Path::new("/tmp/target"),
                    candidates: &[],
                    origin,
                },
                &state,
                app.handle(),
            )
            .await
            .is_none());
            assert!(app.handle().get_webview_window("conflict-review").is_none());
        }
        let state = build_app_state();
        let app = tauri::test::mock_app();
        let candidate = build_conflict_candidate(
            "photo.jpg",
            "/tmp/source/photo.jpg",
            "/tmp/target/photo.jpg",
            30,
            15,
        );
        assert!(create_conflict_review_session(
            ConflictReviewContext {
                task_id: "task-attention",
                task_name: "Task Attention",
                source_root: Path::new("/tmp/source"),
                target_root: Path::new("/tmp/target"),
                candidates: &[candidate],
                origin: SyncOrigin::Manual,
            },
            &state,
            app.handle(),
        )
        .await
        .is_some());
        assert!(app.handle().get_webview_window("conflict-review").is_none());
    }

    #[tokio::test]
    async fn test_create_conflict_review_session_merges_pending_task_session_by_target_path() {
        let state = build_app_state();
        let app = tauri::test::mock_app();
        let app_handle = app.handle().clone();
        let queue_rx = listen_for_named_event::<serde_json::Value, _>(
            &app_handle,
            "conflict-review-queue-changed",
        );
        let update_rx = listen_for_named_event::<serde_json::Value, _>(
            &app_handle,
            "conflict-review-session-updated",
        );
        let source_root = PathBuf::from("/tmp/source");
        let target_root = PathBuf::from("/tmp/target");

        let mut resolved_item = build_conflict_item("photos/a.jpg");
        resolved_item.status = ConflictItemStatus::Skipped;
        resolved_item.note = Some("Skipped earlier".to_string());
        resolved_item.resolved_at_unix_ms = Some(123);
        let pending_item = build_conflict_item("photos/keep.jpg");
        let mut session = build_conflict_session(
            "session-existing",
            "task-merge",
            "Task Merge",
            &source_root,
            &target_root,
            vec![resolved_item, pending_item],
        );
        session.created_at_unix_ms = 100;
        state
            .conflict_review_sessions
            .write()
            .await
            .insert("session-existing".to_string(), session);
        let mut duplicate_resolved_item = build_conflict_item("photos/resolved-from-duplicate.jpg");
        duplicate_resolved_item.status = ConflictItemStatus::SafeCopied;
        duplicate_resolved_item.note = Some("Resolved in duplicate session".to_string());
        duplicate_resolved_item.resolved_at_unix_ms = Some(456);
        let mut duplicate_pending_item = build_conflict_item("photos/from-duplicate.jpg");
        duplicate_pending_item.id = "item-2".to_string();
        let mut duplicate_session = build_conflict_session(
            "session-duplicate",
            "task-merge",
            "Task Merge Duplicate",
            &source_root,
            &target_root,
            vec![duplicate_resolved_item, duplicate_pending_item],
        );
        duplicate_session.created_at_unix_ms = 200;
        state
            .conflict_review_sessions
            .write()
            .await
            .insert("session-duplicate".to_string(), duplicate_session);

        let candidates = vec![
            build_conflict_candidate(
                "photos/a.jpg",
                "/tmp/source/photos/a-v1.jpg",
                "/tmp/target/photos/a.jpg",
                20,
                10,
            ),
            build_conflict_candidate(
                "photos/b.jpg",
                "/tmp/source/photos/b.jpg",
                "/tmp/target/photos/b.jpg",
                30,
                15,
            ),
            build_conflict_candidate(
                "photos/a.jpg",
                "/tmp/source/photos/a-v2.jpg",
                "/tmp/target/photos/a.jpg",
                40,
                25,
            ),
        ];

        let session_id = create_conflict_review_session(
            ConflictReviewContext {
                task_id: "task-merge",
                task_name: "Task Merge Updated",
                source_root: &source_root,
                target_root: &target_root,
                candidates: &candidates,
                origin: SyncOrigin::Scheduled,
            },
            &state,
            &app_handle,
        )
        .await
        .expect("existing session id should be returned");

        assert_eq!(session_id, "session-existing");

        let sessions = state.conflict_review_sessions.read().await;
        assert_eq!(sessions.len(), 1);
        let session = sessions.get("session-existing").unwrap();
        assert_eq!(session.task_name, "Task Merge Updated");
        assert_eq!(session.items.len(), 6);

        let updated_item = session
            .items
            .iter()
            .find(|item| {
                item.target_path == "/tmp/target/photos/a.jpg"
                    && item.status == ConflictItemStatus::Pending
            })
            .expect("target duplicate should create one latest pending item");
        assert_eq!(updated_item.source_path, "/tmp/source/photos/a-v2.jpg");
        assert_eq!(updated_item.source.size, 40);
        assert_eq!(updated_item.target.size, 25);
        assert_eq!(updated_item.status, ConflictItemStatus::Pending);
        assert_eq!(updated_item.note, None);
        assert_eq!(updated_item.resolved_at_unix_ms, None);

        assert!(session
            .items
            .iter()
            .any(|item| item.target_path == "/tmp/target/photos/b.jpg"));
        assert!(session.items.iter().any(|item| {
            item.relative_path == "photos/a.jpg"
                && item.status == ConflictItemStatus::Skipped
                && item.note.as_deref() == Some("Skipped earlier")
        }));
        assert!(session.items.iter().any(|item| {
            item.relative_path == "photos/resolved-from-duplicate.jpg"
                && item.status == ConflictItemStatus::SafeCopied
                && item.note.as_deref() == Some("Resolved in duplicate session")
        }));
        assert_eq!(
            session
                .items
                .iter()
                .filter(|item| item.status == ConflictItemStatus::Pending)
                .count(),
            4
        );
        drop(sessions);

        let queue_event = queue_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("expected conflict-review-queue-changed event");
        assert_eq!(queue_event["sessions"].as_array().unwrap().len(), 1);
        assert_eq!(queue_event["sessions"][0]["id"], "session-existing");
        assert_eq!(queue_event["sessions"][0]["pendingCount"], 4);

        let update_event = update_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("expected conflict-review-session-updated event");
        assert_eq!(update_event["sessionId"], "session-existing");
        assert_eq!(update_event["pendingCount"], 4);

        let logs = state.log_manager.get_logs(Some("task-merge".to_string()));
        assert!(logs.iter().any(|entry| {
            entry.message.contains(
                "Target newer conflicts merged into existing review session: detected=3 added=3 updated=0 session=session-existing",
            )
        }));
    }

    #[tokio::test]
    async fn test_create_conflict_review_session_keeps_same_task_different_roots_separate() {
        let state = build_app_state();
        let app = tauri::test::mock_app();
        let app_handle = app.handle().clone();
        let source_root = PathBuf::from("/tmp/source-old");
        let target_root = PathBuf::from("/tmp/target-old");
        let existing = build_conflict_session(
            "session-old-roots",
            "task-same",
            "Same Task",
            &source_root,
            &target_root,
            vec![build_conflict_item("photos/old.jpg")],
        );
        state
            .conflict_review_sessions
            .write()
            .await
            .insert("session-old-roots".to_string(), existing);

        let candidates = vec![build_conflict_candidate(
            "photos/new.jpg",
            "/tmp/source-new/photos/new.jpg",
            "/tmp/target-new/photos/new.jpg",
            20,
            10,
        )];
        let session_id = create_conflict_review_session(
            ConflictReviewContext {
                task_id: "task-same",
                task_name: "Same Task",
                source_root: &PathBuf::from("/tmp/source-new"),
                target_root: &PathBuf::from("/tmp/target-new"),
                candidates: &candidates,
                origin: SyncOrigin::Manual,
            },
            &state,
            &app_handle,
        )
        .await
        .expect("changed roots should create a separate session");

        assert_ne!(session_id, "session-old-roots");
        let sessions = state.conflict_review_sessions.read().await;
        assert_eq!(sessions.len(), 2);
        assert_eq!(
            sessions.get("session-old-roots").unwrap().target_root,
            "/tmp/target-old"
        );
        assert_eq!(
            sessions.get(&session_id).unwrap().target_root,
            "/tmp/target-new"
        );
    }

    #[tokio::test]
    async fn test_create_conflict_review_session_keeps_other_task_sessions_separate() {
        let state = build_app_state();
        let app = tauri::test::mock_app();
        let app_handle = app.handle().clone();
        let source_root = PathBuf::from("/tmp/source");
        let target_root = PathBuf::from("/tmp/target");
        let existing = build_conflict_session(
            "session-other",
            "task-other",
            "Other Task",
            &source_root,
            &target_root,
            vec![build_conflict_item("photos/other.jpg")],
        );
        state
            .conflict_review_sessions
            .write()
            .await
            .insert("session-other".to_string(), existing);

        let candidates = vec![build_conflict_candidate(
            "photos/new.jpg",
            "/tmp/source/photos/new.jpg",
            "/tmp/target/photos/new.jpg",
            20,
            10,
        )];

        let session_id = create_conflict_review_session(
            ConflictReviewContext {
                task_id: "task-new",
                task_name: "New Task",
                source_root: &source_root,
                target_root: &target_root,
                candidates: &candidates,
                origin: SyncOrigin::Manual,
            },
            &state,
            &app_handle,
        )
        .await
        .expect("new task should create a separate session");

        assert_ne!(session_id, "session-other");
        let sessions = state.conflict_review_sessions.read().await;
        assert_eq!(sessions.len(), 2);
        assert!(sessions.contains_key("session-other"));
        assert!(sessions.contains_key(&session_id));
    }

    #[test]
    fn test_emit_dry_run_diff_batch_prefers_channel_over_event_fallback() {
        let app = tauri::test::mock_app();
        let app_handle = app.handle().clone();
        let event_rx =
            listen_for_named_event::<DryRunDiffBatchEvent, _>(&app_handle, "dry-run-diff-batch");
        let (channel, channel_rx) = build_channel_receiver::<DryRunDiffBatchEvent>();
        let event = DryRunDiffBatchEvent {
            task_id: "task-1".to_string(),
            phase: DryRunPhase::Comparing,
            message: "compare".to_string(),
            summary: DryRunSummary {
                total_files: 2,
                files_to_copy: 1,
                files_modified: 1,
                bytes_to_copy: 2048,
            },
            diffs: vec![FileDiff {
                path: PathBuf::from("a.txt"),
                kind: FileDiffKind::New,
                source_size: Some(1024),
                target_size: None,
                checksum_source: None,
                checksum_target: None,
                target_path: None,
                source_root: None,
            }],
            target_preflight: None,
        };

        emit_dry_run_diff_batch(&app_handle, Some(&channel), &event);

        let received = channel_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("expected dry-run diff batch on channel");
        assert_eq!(received.task_id, "task-1");
        assert_eq!(received.diffs.len(), 1);
        assert!(event_rx.recv_timeout(Duration::from_millis(100)).is_err());
    }

    #[test]
    fn test_emit_dry_run_diff_batch_falls_back_to_event_without_channel() {
        let app = tauri::test::mock_app();
        let app_handle = app.handle().clone();
        let event_rx =
            listen_for_named_event::<DryRunDiffBatchEvent, _>(&app_handle, "dry-run-diff-batch");
        let event = DryRunDiffBatchEvent {
            task_id: "task-1".to_string(),
            phase: DryRunPhase::Comparing,
            message: "compare".to_string(),
            summary: DryRunSummary {
                total_files: 1,
                files_to_copy: 1,
                files_modified: 0,
                bytes_to_copy: 1024,
            },
            diffs: vec![FileDiff {
                path: PathBuf::from("a.txt"),
                kind: FileDiffKind::New,
                source_size: Some(1024),
                target_size: None,
                checksum_source: None,
                checksum_target: None,
                target_path: None,
                source_root: None,
            }],
            target_preflight: None,
        };

        emit_dry_run_diff_batch(&app_handle, None, &event);

        let received = event_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("expected dry-run diff batch fallback event");
        assert_eq!(received.task_id, "task-1");
        assert_eq!(received.diffs.len(), 1);
    }

    #[test]
    fn test_emit_sync_file_batch_prefers_channel_over_event_fallback() {
        let app = tauri::test::mock_app();
        let app_handle = app.handle().clone();
        let event_rx =
            listen_for_named_event::<SyncFileBatchEvent, _>(&app_handle, "sync-file-batch");
        let (channel, channel_rx) = build_channel_receiver::<SyncFileBatchEvent>();
        let event = SyncFileBatchEvent {
            task_id: "task-1".to_string(),
            origin: SyncEventOrigin::Manual,
            entries: vec![SyncFileEntry {
                path: PathBuf::from("copy.txt"),
                kind: FileDiffKind::New,
                status: SyncFileStatus::Copied,
                source_size: Some(1),
                target_size: Some(0),
                error: None,
                target_path: None,
                source_root: None,
            }],
        };

        emit_sync_file_batch(&app_handle, Some(&channel), &event);

        let received = channel_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("expected sync file batch on channel");
        assert_eq!(received.task_id, "task-1");
        assert_eq!(received.entries.len(), 1);
        assert!(event_rx.recv_timeout(Duration::from_millis(100)).is_err());
    }

    #[test]
    fn test_emit_task_log_batch_transport_uses_subscription_and_falls_back_after_unsubscribe() {
        let app = build_managed_mock_app();
        let app_handle = app.handle().clone();
        let event_rx = listen_for_named_event::<crate::logging::LogBatchEvent, _>(
            &app_handle,
            "new-logs-batch",
        );
        let (channel, channel_rx) = build_channel_receiver::<crate::logging::LogBatchEvent>();

        {
            let state = app_handle.state::<AppState>();
            let mut subscriptions = state.task_log_batch_subscriptions.lock().unwrap();
            subscriptions.insert(
                "sub-1".to_string(),
                TaskLogBatchSubscription {
                    task_id: "task-1".to_string(),
                    batch_channel: channel,
                },
            );
        }

        let batch = crate::logging::LogBatchEvent {
            task_id: Some("task-1".to_string()),
            entries: vec![crate::logging::LogEntry {
                id: "1".to_string(),
                timestamp: "2026-04-17T00:00:00Z".to_string(),
                level: "info".to_string(),
                message: "Copy: /tmp/file.txt".to_string(),
                task_id: Some("task-1".to_string()),
                category: crate::logging::LogCategory::FileCopied,
            }],
        };

        emit_task_log_batch_transport(&app_handle, &batch);

        let received = channel_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("expected subscribed task log batch on channel");
        assert_eq!(received.task_id.as_deref(), Some("task-1"));
        assert_eq!(received.entries.len(), 1);
        assert!(event_rx.recv_timeout(Duration::from_millis(100)).is_err());

        {
            let state = app_handle.state::<AppState>();
            let mut subscriptions = state.task_log_batch_subscriptions.lock().unwrap();
            assert!(subscriptions.remove("sub-1").is_some());
        }

        emit_task_log_batch_transport(&app_handle, &batch);

        let fallback = event_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("expected event fallback after unsubscribe");
        assert_eq!(fallback.task_id.as_deref(), Some("task-1"));
        assert_eq!(fallback.entries.len(), 1);
    }

    #[tokio::test]
    async fn test_create_sync_task_internal_rejects_unsupported_custom_recurring_cron() {
        let state = build_app_state();

        let error = create_sync_task_internal(
            SyncTaskRecord {
                id: "task-recurring-invalid".to_string(),
                name: "Task".to_string(),
                source: "/tmp/source".to_string(),
                target: "/tmp/target".to_string(),
                source_bookmark: None,
                source_network_mount: None,
                target_bookmark: None,
                target_network_mount: None,
                checksum_mode: false,
                verify_after_copy: true,
                exclusion_sets: Vec::new(),
                watch_mode: false,
                auto_unmount: false,
                source_type: Some(SourceType::Path),
                source_uuid: None,
                source_uuid_type: None,
                source_sub_path: None,
                source_identity: None,
                recurring_schedules: vec![RecurringScheduleRecord {
                    id: "schedule-1".to_string(),
                    cron_expression: "*/15 9-17 * * 1-5".to_string(),
                    timezone: "Asia/Seoul".to_string(),
                    enabled: true,
                    checksum_mode: false,
                    retention_count: 20,
                }],
                save_rule_id: None,
                extra_sources: Default::default(),
                skip_previously_copied: false,
            },
            None,
            None,
            None,
            &state,
        )
        .await
        .expect_err("create should reject unsupported custom cron");

        assert!(error.contains("guided preset-compatible"));

        let tasks = state
            .config_store
            .load_tasks()
            .expect("tasks should remain readable");
        assert!(tasks.is_empty(), "invalid create must not persist any task");
    }

    #[tokio::test]
    async fn test_create_sync_task_internal_rejects_invalid_recurring_schedule_id() {
        let state = build_app_state();

        let error = create_sync_task_internal(
            SyncTaskRecord {
                id: "task-recurring-invalid-id".to_string(),
                name: "Task".to_string(),
                source: "/tmp/source".to_string(),
                target: "/tmp/target".to_string(),
                source_bookmark: None,
                source_network_mount: None,
                target_bookmark: None,
                target_network_mount: None,
                checksum_mode: false,
                verify_after_copy: true,
                exclusion_sets: Vec::new(),
                watch_mode: false,
                auto_unmount: false,
                source_type: Some(SourceType::Path),
                source_uuid: None,
                source_uuid_type: None,
                source_sub_path: None,
                source_identity: None,
                recurring_schedules: vec![RecurringScheduleRecord {
                    id: "../../schedule".to_string(),
                    cron_expression: "15 9 * * 1,3".to_string(),
                    timezone: "Asia/Seoul".to_string(),
                    enabled: true,
                    checksum_mode: false,
                    retention_count: 20,
                }],
                save_rule_id: None,
                extra_sources: Default::default(),
                skip_previously_copied: false,
            },
            None,
            None,
            None,
            &state,
        )
        .await
        .expect_err("create should reject invalid recurring schedule id");

        assert!(error.contains("Recurring schedule id contains invalid characters"));

        let tasks = state
            .config_store
            .load_tasks()
            .expect("tasks should remain readable");
        assert!(tasks.is_empty(), "invalid create must not persist any task");
    }

    #[tokio::test]
    async fn test_create_sync_task_internal_normalizes_empty_bookmarks_before_persist() {
        let state = build_app_state();

        let created = create_sync_task_internal(
            SyncTaskRecord {
                id: "task-empty-bookmarks".to_string(),
                name: "Task".to_string(),
                source: "/tmp/source".to_string(),
                target: "/tmp/target".to_string(),
                source_bookmark: Some(String::new()),
                source_network_mount: Some(build_network_mount_with_credentials(
                    "smb://alice:secret@nas.local/share",
                    None,
                )),
                target_bookmark: Some("   ".to_string()),
                target_network_mount: Some(build_network_mount_with_credentials(
                    "smb://backup-user:target-secret@nas.local/share",
                    Some("saved-user"),
                )),
                checksum_mode: false,
                verify_after_copy: true,
                exclusion_sets: Vec::new(),
                watch_mode: false,
                auto_unmount: false,
                source_type: Some(SourceType::Path),
                source_uuid: None,
                source_uuid_type: None,
                source_sub_path: None,
                source_identity: None,
                recurring_schedules: Vec::new(),
                save_rule_id: None,
                extra_sources: Default::default(),
                skip_previously_copied: false,
            },
            None,
            None,
            None,
            &state,
        )
        .await
        .expect("create should succeed");

        assert_eq!(created.source_bookmark, None);
        assert_eq!(created.target_bookmark, None);
        assert_eq!(
            created
                .source_network_mount
                .as_ref()
                .expect("source network mount should exist")
                .remount_url,
            "smb://nas.local/share"
        );
        assert_eq!(
            created
                .source_network_mount
                .as_ref()
                .expect("source network mount should exist")
                .username
                .as_deref(),
            Some("alice")
        );
        assert_eq!(
            created
                .target_network_mount
                .as_ref()
                .expect("target network mount should exist")
                .remount_url,
            "smb://nas.local/share"
        );
        assert_eq!(
            created
                .target_network_mount
                .as_ref()
                .expect("target network mount should exist")
                .username
                .as_deref(),
            Some("saved-user")
        );

        let tasks = state
            .config_store
            .load_tasks()
            .expect("tasks should remain readable");
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].source_bookmark, None);
        assert_eq!(tasks[0].target_bookmark, None);
        assert_eq!(
            tasks[0]
                .source_network_mount
                .as_ref()
                .expect("source network mount should exist")
                .remount_url,
            "smb://nas.local/share"
        );
        assert_eq!(
            tasks[0]
                .source_network_mount
                .as_ref()
                .expect("source network mount should exist")
                .username
                .as_deref(),
            Some("alice")
        );
        let raw = std::fs::read_to_string(state.config_store.tasks_file_path())
            .expect("tasks file should exist");
        assert!(!raw.contains("secret@"));
        assert!(!raw.contains("target-secret@"));
    }

    #[test]
    fn test_canonicalize_repaired_config_store_file_scrubs_network_mount_credentials() {
        let content = serde_yaml::to_string(&vec![SyncTaskRecord {
            id: "task-repair".to_string(),
            name: "Task".to_string(),
            source: "/Volumes/share/source".to_string(),
            source_bookmark: None,
            source_network_mount: Some(build_network_mount_with_credentials(
                "smb://alice:secret@nas.local/share",
                None,
            )),
            target: "/Volumes/share/target".to_string(),
            target_bookmark: None,
            target_network_mount: Some(build_network_mount_with_credentials(
                "smb://backup-user:target-secret@nas.local/share",
                Some("saved-user"),
            )),
            checksum_mode: false,
            verify_after_copy: true,
            exclusion_sets: Vec::new(),
            watch_mode: false,
            auto_unmount: false,
            source_type: Some(SourceType::Path),
            source_uuid: None,
            source_uuid_type: None,
            source_sub_path: None,
            source_identity: None,
            recurring_schedules: Vec::new(),
            save_rule_id: None,
            extra_sources: Default::default(),
            skip_previously_copied: false,
        }])
        .expect("repair content should serialize");

        let canonical = crate::canonicalize_repaired_config_store_file(
            crate::ConfigStoreFileScope::SyncTasks,
            &content,
        )
        .expect("repair canonicalization should succeed");

        assert!(!canonical.contains("secret@"));
        assert!(!canonical.contains("target-secret@"));
        assert!(canonical.contains("remountUrl: smb://nas.local/share"));
        assert!(canonical.contains("username: alice"));
        assert!(canonical.contains("username: saved-user"));
    }

    #[test]
    fn test_plan_keychain_credential_action_keeps_existing_for_blank_password() {
        let mount = build_network_mount();
        let credential = crate::NetworkCredentialPayload {
            password: Some(String::new()),
        };
        let (action, password) =
            crate::plan_keychain_credential_action(Some(&mount), Some(&mount), Some(&credential));

        assert_eq!(action, KeychainCredentialAction::KeepExisting);
        assert_eq!(password, None);
    }

    #[test]
    fn test_plan_keychain_credential_action_deletes_only_when_mount_removed() {
        let mount = build_network_mount();
        let (action, password) = crate::plan_keychain_credential_action(Some(&mount), None, None);

        assert_eq!(action, KeychainCredentialAction::DeleteExisting);
        assert_eq!(password, None);
    }

    #[test]
    fn test_plan_keychain_credential_action_stores_new_password_when_provided() {
        let mount = build_network_mount();
        let credential = crate::NetworkCredentialPayload {
            password: Some("secret".to_string()),
        };
        let (action, password) =
            crate::plan_keychain_credential_action(Some(&mount), Some(&mount), Some(&credential));

        assert_eq!(action, KeychainCredentialAction::StoreNew);
        assert_eq!(password, Some("secret"));
    }

    #[test]
    fn test_plan_keychain_credential_action_keeps_existing_for_metadata_only_change() {
        let previous_mount = build_network_mount();
        let mut next_mount = build_network_mount();
        next_mount.relative_path_from_mount_root = "photos/raw".to_string();
        next_mount.username = Some("different-user".to_string());

        let (action, password) =
            crate::plan_keychain_credential_action(Some(&previous_mount), Some(&next_mount), None);

        assert_eq!(action, KeychainCredentialAction::KeepExisting);
        assert_eq!(password, None);
    }

    #[tokio::test]
    async fn test_patch_sync_task_internal_rolls_back_keychain_when_second_secret_store_fails() {
        let _guard = keychain_test_guard().await;
        test_reset_keychain();
        let state = build_app_state();
        let existing_mount = build_network_mount();
        let existing_task = SyncTaskRecord {
            id: "task-network-update".to_string(),
            name: "Task".to_string(),
            source: "/Volumes/share/source".to_string(),
            source_bookmark: None,
            source_network_mount: Some(existing_mount.clone()),
            target: "/Volumes/share/target".to_string(),
            target_bookmark: None,
            target_network_mount: Some(existing_mount.clone()),
            checksum_mode: false,
            verify_after_copy: true,
            exclusion_sets: Vec::new(),
            watch_mode: false,
            auto_unmount: false,
            source_type: Some(SourceType::Path),
            source_uuid: None,
            source_uuid_type: None,
            source_sub_path: None,
            source_identity: None,
            recurring_schedules: Vec::new(),
            save_rule_id: None,
            extra_sources: Default::default(),
            skip_previously_copied: false,
        };
        state
            .config_store
            .save_tasks(std::slice::from_ref(&existing_task))
            .expect("task should save");
        test_put_secret(
            "task-network-update",
            crate::network_mount::NetworkMountRole::Source,
            "old-source",
        );
        test_put_secret(
            "task-network-update",
            crate::network_mount::NetworkMountRole::Target,
            "old-target",
        );
        test_fail_next_store(
            "task-network-update",
            crate::network_mount::NetworkMountRole::Target,
        );

        let error = patch_sync_task_internal_core(
            UpdateSyncTaskRequest {
                task_id: "task-network-update".to_string(),
                source_network_mount: Some(existing_mount.clone()),
                target_network_mount: Some(existing_mount.clone()),
                ..Default::default()
            },
            Some(crate::NetworkCredentialPayload {
                password: Some("new-source".to_string()),
            }),
            Some(crate::NetworkCredentialPayload {
                password: Some("new-target".to_string()),
            }),
            &state,
        )
        .await
        .expect_err("update should fail");

        assert!(error.contains("Injected keychain store failure"));
        assert_eq!(
            test_get_secret(
                "task-network-update",
                crate::network_mount::NetworkMountRole::Source
            ),
            Some("old-source".to_string())
        );
        assert_eq!(
            test_get_secret(
                "task-network-update",
                crate::network_mount::NetworkMountRole::Target
            ),
            Some("old-target".to_string())
        );
        let tasks = state
            .config_store
            .load_tasks()
            .expect("tasks should remain readable");
        assert_eq!(tasks.len(), 1);
        assert_eq!(
            tasks[0].source_network_mount,
            existing_task.source_network_mount
        );
        assert_eq!(
            tasks[0].target_network_mount,
            existing_task.target_network_mount
        );
    }

    #[tokio::test]
    async fn test_delete_sync_task_internal_rolls_back_config_and_keychain_when_secret_delete_fails(
    ) {
        let _guard = keychain_test_guard().await;
        test_reset_keychain();
        let state = build_app_state();
        let existing_task = SyncTaskRecord {
            id: "task-network-delete".to_string(),
            name: "Task".to_string(),
            source: "/Volumes/share/source".to_string(),
            source_bookmark: None,
            source_network_mount: Some(build_network_mount()),
            target: "/Volumes/share/target".to_string(),
            target_bookmark: None,
            target_network_mount: Some(build_network_mount()),
            checksum_mode: false,
            verify_after_copy: true,
            exclusion_sets: Vec::new(),
            watch_mode: false,
            auto_unmount: false,
            source_type: Some(SourceType::Path),
            source_uuid: None,
            source_uuid_type: None,
            source_sub_path: None,
            source_identity: None,
            recurring_schedules: Vec::new(),
            save_rule_id: None,
            extra_sources: Default::default(),
            skip_previously_copied: false,
        };
        state
            .config_store
            .save_tasks(std::slice::from_ref(&existing_task))
            .expect("task should save");
        test_put_secret(
            "task-network-delete",
            crate::network_mount::NetworkMountRole::Source,
            "source-secret",
        );
        test_put_secret(
            "task-network-delete",
            crate::network_mount::NetworkMountRole::Target,
            "target-secret",
        );
        test_fail_next_delete(
            "task-network-delete",
            crate::network_mount::NetworkMountRole::Target,
        );

        let error = delete_sync_task_internal_core("task-network-delete", &state)
            .expect_err("delete should fail");

        assert!(error.contains("Injected keychain delete failure"));
        let tasks = state
            .config_store
            .load_tasks()
            .expect("tasks should remain readable");
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].id, "task-network-delete");
        assert_eq!(
            test_get_secret(
                "task-network-delete",
                crate::network_mount::NetworkMountRole::Source
            ),
            Some("source-secret".to_string())
        );
        assert_eq!(
            test_get_secret(
                "task-network-delete",
                crate::network_mount::NetworkMountRole::Target
            ),
            Some("target-secret".to_string())
        );
    }

    #[test]
    fn test_persist_patched_sync_task_keeps_save_when_history_maintenance_fails() {
        let state = build_app_state();

        state
            .config_store
            .save_tasks(&[SyncTaskRecord {
                id: "task-1".to_string(),
                name: "Original Task".to_string(),
                source: "/tmp/source".to_string(),
                target: "/tmp/target".to_string(),
                source_bookmark: None,
                source_network_mount: None,
                target_bookmark: None,
                target_network_mount: None,
                checksum_mode: false,
                verify_after_copy: true,
                exclusion_sets: Vec::new(),
                watch_mode: false,
                auto_unmount: false,
                source_type: Some(SourceType::Path),
                source_uuid: None,
                source_uuid_type: None,
                source_sub_path: None,
                source_identity: None,
                recurring_schedules: vec![RecurringScheduleRecord {
                    id: "schedule-1".to_string(),
                    cron_expression: "0 9 * * *".to_string(),
                    timezone: "UTC".to_string(),
                    enabled: true,
                    checksum_mode: false,
                    retention_count: 5,
                }],
                save_rule_id: None,
                extra_sources: Default::default(),
                skip_previously_copied: false,
            }])
            .expect("tasks should save");

        let history_path = state
            .recurring_schedule_history_store
            .history_file_path("task-1", "schedule-1")
            .expect("history path should resolve");
        std::fs::create_dir_all(history_path.parent().expect("history dir should exist"))
            .expect("history dir should be created");
        std::fs::write(&history_path, "not: [valid").expect("malformed history should write");

        let (updated, warnings) = persist_patched_sync_task_and_collect_history_warnings(
            UpdateSyncTaskRequest {
                task_id: "task-1".to_string(),
                name: Some("Updated Task".to_string()),
                ..Default::default()
            },
            &state,
        )
        .expect("task patch should succeed despite history maintenance failure");

        assert_eq!(updated.name, "Updated Task");

        let tasks = state
            .config_store
            .load_tasks()
            .expect("tasks should remain readable");
        assert_eq!(tasks[0].name, "Updated Task");
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("Recurring schedule history retention maintenance warning"));
        assert!(warnings[0].contains("schedule 'schedule-1'"));
    }

    #[test]
    fn test_recurring_detail_capture_is_not_limited_by_global_log_ring() {
        let state = build_app_state();
        let detail_buffer = Arc::new(StdMutex::new(Vec::new()));

        for index in 0..150 {
            emit_task_log_with_recurring_detail(
                &state.log_manager,
                Some(&detail_buffer),
                "info",
                &format!("Copy: /tmp/file-{index}.txt"),
                Some("task-detail".to_string()),
                crate::logging::LogCategory::FileCopied,
                Option::<&tauri::AppHandle>::None,
            );
        }

        let task_logs = state.log_manager.get_logs(Some("task-detail".to_string()));
        assert_eq!(task_logs.len(), 100);

        let detail_entries = snapshot_recurring_schedule_detail_entries(&detail_buffer);
        assert_eq!(detail_entries.len(), 150);
        assert_eq!(
            detail_entries.first().map(|entry| entry.message.as_str()),
            Some("Copy: /tmp/file-0.txt")
        );
        assert_eq!(
            detail_entries.last().map(|entry| entry.message.as_str()),
            Some("Copy: /tmp/file-149.txt")
        );

        state
            .recurring_schedule_history_store
            .write_history(
                "task-detail",
                "schedule-detail",
                &[RecurringScheduleHistoryEntry {
                    scheduled_for: "2026-03-30T01:00:00Z".to_string(),
                    started_at: "2026-03-30T01:00:01Z".to_string(),
                    finished_at: "2026-03-30T01:00:02Z".to_string(),
                    status: RecurringScheduleHistoryStatus::Success,
                    checksum_mode: false,
                    cron_expression: "0 * * * *".to_string(),
                    timezone: "UTC".to_string(),
                    message: "detail capture".to_string(),
                    error_detail: None,
                    conflict_count: 0,
                    detail_entries: detail_entries.clone(),
                }],
            )
            .expect("history should write");

        let history = state
            .recurring_schedule_history_store
            .read_history("task-detail", "schedule-detail")
            .expect("history should read");
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].detail_entries.len(), 150);
    }

    #[tokio::test]
    async fn test_resolve_conflict_items_internal_rename_then_copy_updates_files_session_and_logs()
    {
        let state = build_app_state();
        let temp = tempdir().expect("tempdir should be created");
        let source_root = temp.path().join("source");
        let target_root = temp.path().join("target");
        let relative_path = "photos/a.jpg";
        let source_path = source_root.join(relative_path);
        let target_path = target_root.join(relative_path);

        std::fs::create_dir_all(source_path.parent().unwrap()).unwrap();
        std::fs::create_dir_all(target_path.parent().unwrap()).unwrap();
        std::fs::write(&source_path, "new-photo").unwrap();
        std::fs::write(&target_path, "old-photo").unwrap();

        let item =
            build_conflict_item_with_paths("item-1", relative_path, &source_path, &target_path)
                .await;
        let session = build_conflict_session(
            "session-rename",
            "task-rename",
            "Task Rename",
            &source_root,
            &target_root,
            vec![item],
        );
        state
            .conflict_review_sessions
            .write()
            .await
            .insert("session-rename".to_string(), session);

        let result = resolve_conflict_items_internal(
            "session-rename".to_string(),
            vec![ConflictResolutionRequest {
                item_id: "item-1".to_string(),
                action: ConflictResolutionAction::RenameThenCopy,
            }],
            None,
            &state,
        )
        .await
        .expect("rename then copy should succeed");

        assert_eq!(result.processed_count, 1);
        assert_eq!(result.pending_count, 0);
        assert!(result.failures.is_empty());
        assert_eq!(std::fs::read_to_string(&target_path).unwrap(), "new-photo");

        let sibling_paths: Vec<PathBuf> = std::fs::read_dir(target_path.parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        assert_eq!(sibling_paths.len(), 2);
        let backup_path = sibling_paths
            .into_iter()
            .find(|path| path != &target_path)
            .expect("renamed backup should exist");
        assert_eq!(std::fs::read_to_string(&backup_path).unwrap(), "old-photo");

        let sessions = state.conflict_review_sessions.read().await;
        let session = sessions.get("session-rename").unwrap();
        let item = &session.items[0];
        assert_eq!(item.status, ConflictItemStatus::SafeCopied);
        assert!(item
            .note
            .as_deref()
            .unwrap_or_default()
            .contains("Renamed existing target to"));
        assert!(item.resolved_at_unix_ms.is_some());
        drop(sessions);

        let logs = state.log_manager.get_logs(Some("task-rename".to_string()));
        assert!(logs.iter().any(|entry| {
            entry.level == "success"
                && entry
                    .message
                    .contains("Conflict review [session-rename] renamed target then copied source: photos/a.jpg")
        }));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_resolve_conflict_items_internal_rename_then_copy_rejects_parent_symlink() {
        let state = build_app_state();
        let temp = tempdir().expect("tempdir should be created");
        let source_root = temp.path().join("source");
        let target_root = temp.path().join("target");
        let outside_root = temp.path().join("outside");
        let relative_path = "linked-parent/a.jpg";
        let source_path = source_root.join(relative_path);
        let target_parent = target_root.join("linked-parent");
        let target_path = target_parent.join("a.jpg");
        let outside_target = outside_root.join("a.jpg");

        std::fs::create_dir_all(source_path.parent().unwrap()).unwrap();
        std::fs::create_dir_all(&outside_root).unwrap();
        std::fs::create_dir_all(&target_root).unwrap();
        std::fs::write(&source_path, "new-photo").unwrap();
        std::fs::write(&outside_target, "outside-original").unwrap();
        std::os::unix::fs::symlink(&outside_root, &target_parent)
            .expect("parent symlink should create");

        let item =
            build_conflict_item_with_paths("item-link", relative_path, &source_path, &target_path)
                .await;
        let session = build_conflict_session(
            "session-parent-link",
            "task-parent-link",
            "Task Parent Link",
            &source_root,
            &target_root,
            vec![item],
        );
        state
            .conflict_review_sessions
            .write()
            .await
            .insert("session-parent-link".to_string(), session);

        let result = resolve_conflict_items_internal(
            "session-parent-link".to_string(),
            vec![ConflictResolutionRequest {
                item_id: "item-link".to_string(),
                action: ConflictResolutionAction::RenameThenCopy,
            }],
            None,
            &state,
        )
        .await
        .expect("symlink rejection should be reported in result");

        assert_eq!(result.processed_count, 0);
        assert_eq!(result.pending_count, 1);
        assert_eq!(result.failures.len(), 1);
        assert!(result.failures[0]
            .message
            .contains("Refusing to write through symlink"));
        assert_eq!(
            std::fs::read_to_string(&outside_target).expect("outside target should be readable"),
            "outside-original"
        );

        let sessions = state.conflict_review_sessions.read().await;
        let session = sessions.get("session-parent-link").unwrap();
        let item = &session.items[0];
        assert_eq!(item.status, ConflictItemStatus::Pending);
        assert!(item.resolved_at_unix_ms.is_none());
    }

    #[tokio::test]
    async fn test_resolve_conflict_items_internal_records_failure_log_and_note_on_copy_error() {
        let state = build_app_state();
        let temp = tempdir().expect("tempdir should be created");
        let source_root = temp.path().join("source");
        let target_root = temp.path().join("target");
        let relative_path = "docs/missing.txt";
        let source_path = source_root.join(relative_path);
        let target_path = target_root.join(relative_path);

        std::fs::create_dir_all(source_path.parent().unwrap()).unwrap();
        std::fs::create_dir_all(target_path.parent().unwrap()).unwrap();
        std::fs::write(&source_path, "original-source").unwrap();
        std::fs::write(&target_path, "existing-target").unwrap();

        let item = build_conflict_item_with_paths(
            "item-missing",
            relative_path,
            &source_path,
            &target_path,
        )
        .await;
        std::fs::remove_file(&source_path).unwrap();

        let session = build_conflict_session(
            "session-missing",
            "task-missing",
            "Task Missing",
            &source_root,
            &target_root,
            vec![item],
        );
        state
            .conflict_review_sessions
            .write()
            .await
            .insert("session-missing".to_string(), session);

        let result = resolve_conflict_items_internal(
            "session-missing".to_string(),
            vec![ConflictResolutionRequest {
                item_id: "item-missing".to_string(),
                action: ConflictResolutionAction::ForceCopy,
            }],
            None,
            &state,
        )
        .await
        .expect("failure should be reported in the result, not as a command error");

        assert_eq!(result.processed_count, 0);
        assert_eq!(result.pending_count, 1);
        assert_eq!(result.failures.len(), 1);
        assert!(result.failures[0]
            .message
            .contains("Failed to open source file"));

        let sessions = state.conflict_review_sessions.read().await;
        let session = sessions.get("session-missing").unwrap();
        let item = &session.items[0];
        assert_eq!(item.status, ConflictItemStatus::Pending);
        assert!(item
            .note
            .as_deref()
            .unwrap_or_default()
            .contains("Failed to open source file"));
        assert!(item.resolved_at_unix_ms.is_none());
        drop(sessions);

        let logs = state.log_manager.get_logs(Some("task-missing".to_string()));
        assert!(logs.iter().any(|entry| {
            entry.level == "error"
                && entry
                    .message
                    .contains("Conflict review [session-missing] failed to force copy source over target: docs/missing.txt")
        }));
    }

    #[tokio::test]
    async fn test_close_conflict_review_session_internal_skips_pending_items_and_logs_each_one() {
        let state = build_app_state();
        let source_root = PathBuf::from("/tmp/source-root");
        let target_root = PathBuf::from("/tmp/target-root");
        let session = build_conflict_session(
            "session-close",
            "task-close",
            "Task Close",
            &source_root,
            &target_root,
            vec![
                build_conflict_item("photos/a.jpg"),
                build_conflict_item("photos/b.jpg"),
            ],
        );
        state
            .conflict_review_sessions
            .write()
            .await
            .insert("session-close".to_string(), session);

        let result =
            close_conflict_review_session_internal("session-close".to_string(), true, None, &state)
                .await
                .expect("closing with force skip should succeed");

        assert!(result.closed);
        assert!(result.had_pending);
        assert_eq!(result.skipped_count, 2);
        assert!(state
            .conflict_review_sessions
            .read()
            .await
            .get("session-close")
            .is_none());

        let logs = state.log_manager.get_logs(Some("task-close".to_string()));
        assert_eq!(logs.len(), 2);
        assert!(logs.iter().all(|entry| {
            entry.level == "warning"
                && entry
                    .message
                    .contains("Conflict review [session-close] skipped pending item on close:")
        }));
    }

    #[tokio::test]
    async fn test_close_conflict_review_session_internal_keeps_pending_session_without_force_skip()
    {
        let state = build_app_state();
        let source_root = PathBuf::from("/tmp/source-root");
        let target_root = PathBuf::from("/tmp/target-root");
        let session = build_conflict_session(
            "session-stay-open",
            "task-stay-open",
            "Task Stay Open",
            &source_root,
            &target_root,
            vec![build_conflict_item("photos/c.jpg")],
        );
        state
            .conflict_review_sessions
            .write()
            .await
            .insert("session-stay-open".to_string(), session);

        let result = close_conflict_review_session_internal(
            "session-stay-open".to_string(),
            false,
            None,
            &state,
        )
        .await
        .expect("closing without force skip should return a result");

        assert!(!result.closed);
        assert!(result.had_pending);
        assert_eq!(result.skipped_count, 0);
        assert!(state
            .conflict_review_sessions
            .read()
            .await
            .get("session-stay-open")
            .is_some());
        assert!(state
            .log_manager
            .get_logs(Some("task-stay-open".to_string()))
            .is_empty());
    }

    #[test]
    fn test_has_autostart_arg_detects_flag() {
        assert!(has_autostart_arg(["syncwatcher", "--autostart"]));
        assert!(!has_autostart_arg(["syncwatcher", "--verbose"]));
    }

    #[test]
    fn test_owner_license_debug_token_from_args_extracts_secret() {
        let token = owner_license_debug_token_from_args([
            "syncwatcher",
            "--owner-license-debug=my-secret-token",
        ]);

        assert_eq!(token.as_deref(), Some("my-secret-token"));
    }

    #[test]
    fn test_owner_license_debug_token_from_args_rejects_empty_secret() {
        let token = owner_license_debug_token_from_args(["syncwatcher", "--owner-license-debug="]);

        assert_eq!(token, None);
    }

    #[test]
    fn test_mcp_auth_token_from_args_extracts_secret() {
        let token =
            mcp_auth_token_from_args(["syncwatcher", "--mcp-stdio", "--mcp-token", "secret-token"])
                .expect("mcp token should parse");

        assert_eq!(token, "secret-token");
    }

    #[test]
    fn test_mcp_auth_token_from_args_requires_non_empty_secret() {
        let error = mcp_auth_token_from_args(["syncwatcher", "--mcp-stdio", "--mcp-token="])
            .expect_err("empty token should be rejected");

        assert!(error.contains("--mcp-token"));
    }

    #[tokio::test]
    async fn test_validate_control_plane_auth_rejects_missing_auth_token() {
        let state = build_app_state();
        state
            .config_store
            .load_settings()
            .expect("settings should initialize token");
        let error = validate_control_plane_auth(
            &ControlPlaneRequest {
                request_id: "req-missing-token".to_string(),
                method: "syncwatcher_get_settings".to_string(),
                auth_token: None,
                params: serde_json::json!({}),
            },
            &state,
        )
        .expect_err("missing token should be rejected");

        assert!(error.contains("missing"));
    }

    #[tokio::test]
    async fn test_validate_control_plane_auth_rejects_stale_auth_token_after_rotation() {
        let state = build_app_state();
        let initial_token = state
            .config_store
            .load_settings()
            .expect("settings should initialize token")
            .mcp_auth_token
            .expect("initial token should exist");
        state
            .config_store
            .regenerate_mcp_auth_token()
            .expect("token should rotate");
        let error = validate_control_plane_auth(
            &ControlPlaneRequest {
                request_id: "req-stale-token".to_string(),
                method: "syncwatcher_get_settings".to_string(),
                auth_token: Some(initial_token),
                params: serde_json::json!({}),
            },
            &state,
        )
        .expect_err("stale token should be rejected");

        assert!(error.contains("mismatch"));
    }

    #[test]
    fn test_decide_autostart_launch_without_arg_keeps_normal_launch() {
        let decision = decide_autostart_launch(false, Ok(true));

        assert!(!decision.argv_present);
        assert_eq!(decision.autolaunch_enabled, None);
        assert!(!decision.hidden_start_accepted);
        assert_eq!(decision.reject_reason, None);
        assert_eq!(decision.status_error, None);
    }

    #[test]
    fn test_decide_autostart_launch_accepts_only_when_enabled() {
        let decision = decide_autostart_launch(true, Ok(true));

        assert!(decision.argv_present);
        assert_eq!(decision.autolaunch_enabled, Some(true));
        assert!(decision.hidden_start_accepted);
        assert_eq!(decision.reject_reason, None);
        assert_eq!(decision.status_error, None);
    }

    #[test]
    fn test_decide_autostart_launch_rejects_disabled_login_item() {
        let decision = decide_autostart_launch(true, Ok(false));

        assert!(decision.argv_present);
        assert_eq!(decision.autolaunch_enabled, Some(false));
        assert!(!decision.hidden_start_accepted);
        assert_eq!(decision.reject_reason, Some("launch_at_login_disabled"));
        assert_eq!(decision.status_error, None);
    }

    #[test]
    fn test_decide_autostart_launch_rejects_status_errors() {
        let decision = decide_autostart_launch(true, Err("failed".to_string()));

        assert!(decision.argv_present);
        assert_eq!(decision.autolaunch_enabled, None);
        assert!(!decision.hidden_start_accepted);
        assert_eq!(
            decision.reject_reason,
            Some("launch_at_login_status_unavailable")
        );
        assert_eq!(decision.status_error.as_deref(), Some("failed"));
    }

    #[test]
    fn test_launch_at_login_status_or_default_falls_back_to_false() {
        assert!(launch_at_login_status_or_default(Ok(true)));
        assert!(!launch_at_login_status_or_default(
            Err("failed".to_string())
        ));
    }

    #[test]
    fn test_runtime_desired_watch_sources_uses_watch_mode_only() {
        let tasks = vec![
            build_runtime_task("a", "/src/a", true),
            build_runtime_task("b", "/src/b", false),
            build_runtime_task("c", "/src/c", true),
        ];

        let desired = runtime_desired_watch_sources(&tasks);
        assert_eq!(desired.len(), 2);
        assert_eq!(desired.get("a"), Some(&"/src/a".to_string()));
        assert_eq!(desired.get("c"), Some(&"/src/c".to_string()));
        assert!(!desired.contains_key("b"));
    }

    #[test]
    fn test_runtime_watch_bootstrap_task_ids_use_watch_mode_only() {
        let tasks = vec![
            build_runtime_task("a", "/src/a", true),
            build_runtime_task("b", "/src/b", false),
            build_runtime_task(
                "uuid-watch",
                "[VOLUME_UUID:07497716-6027-3FE9-B418-6BEA262C7D2F]/",
                true,
            ),
        ];

        assert_eq!(
            runtime_watch_bootstrap_task_ids(&tasks),
            vec!["a".to_string(), "uuid-watch".to_string(),]
        );
    }

    #[test]
    fn test_runtime_watch_task_needs_restart_when_new_stopped_or_source_changed() {
        let managed_sources =
            HashMap::from([("task-1".to_string(), "/Volumes/old/source".to_string())]);
        let watching_now = HashSet::from(["task-1".to_string()]);
        let watching_source_paths = HashMap::new();

        assert!(!runtime_watch_task_needs_restart(
            "task-1",
            "/Volumes/old/source",
            &managed_sources,
            &watching_now,
            &watching_source_paths,
        ));
        assert!(runtime_watch_task_needs_restart(
            "task-2",
            "/Volumes/new/source",
            &managed_sources,
            &watching_now,
            &watching_source_paths,
        ));
        assert!(runtime_watch_task_needs_restart(
            "task-1",
            "/Volumes/new/source",
            &managed_sources,
            &watching_now,
            &watching_source_paths,
        ));
        assert!(runtime_watch_task_needs_restart(
            "task-1",
            "/Volumes/old/source",
            &managed_sources,
            &HashSet::new(),
            &watching_source_paths,
        ));
    }

    #[test]
    fn test_runtime_watch_restart_plan_restarts_uuid_task_when_registered_watcher_root_is_stale() {
        let stale_mount = tempdir().unwrap();
        let stale_watch_root = stale_mount.path().join("DCIM");
        std::fs::create_dir_all(&stale_watch_root).unwrap();
        let stale_watch_root = stale_watch_root.to_string_lossy().to_string();

        let desired_sources = HashMap::from([(
            "uuid-watch".to_string(),
            "[DISK_UUID:disk-a]/DCIM".to_string(),
        )]);
        let managed_sources = desired_sources.clone();
        let watching_now = HashSet::from(["uuid-watch".to_string()]);
        let watching_source_paths =
            HashMap::from([("uuid-watch".to_string(), stale_watch_root.clone())]);

        assert!(runtime_watch_restart_task_ids(
            &desired_sources,
            &managed_sources,
            &watching_now,
            &watching_source_paths,
        )
        .is_empty());

        drop(stale_mount);

        assert_eq!(
            runtime_watch_restart_task_ids(
                &desired_sources,
                &managed_sources,
                &watching_now,
                &watching_source_paths,
            ),
            vec!["uuid-watch".to_string()]
        );
    }

    #[test]
    fn test_runtime_watch_restart_plan_does_not_restart_when_uuid_task_is_already_tracking_current_root(
    ) {
        let current_mount = tempdir().unwrap();
        let current_watch_root = current_mount.path().join("DCIM");
        std::fs::create_dir_all(&current_watch_root).unwrap();
        let current_watch_root = current_watch_root.to_string_lossy().to_string();

        let desired_sources = HashMap::from([(
            "uuid-watch".to_string(),
            "[DISK_UUID:disk-a]/DCIM".to_string(),
        )]);
        let managed_sources = desired_sources.clone();
        let watching_now = HashSet::from(["uuid-watch".to_string()]);
        let watching_source_paths = HashMap::from([("uuid-watch".to_string(), current_watch_root)]);

        assert!(runtime_watch_restart_task_ids(
            &desired_sources,
            &managed_sources,
            &watching_now,
            &watching_source_paths,
        )
        .is_empty());
    }

    #[test]
    fn test_should_reconcile_runtime_watchers_for_volume_change_requires_mount_diff() {
        assert!(!should_reconcile_runtime_watchers_for_volume_change(
            &Vec::new(),
            &Vec::new()
        ));
        assert!(should_reconcile_runtime_watchers_for_volume_change(
            &["/Volumes/CARD".to_string()],
            &Vec::new()
        ));
        assert!(should_reconcile_runtime_watchers_for_volume_change(
            &Vec::new(),
            &["/Volumes/CARD".to_string()]
        ));
    }

    #[test]
    fn test_can_enqueue_runtime_watch_bootstrap_task_blocks_syncing_queued_and_pending() {
        let syncing = HashSet::from(["syncing".to_string()]);
        let queued = HashSet::from(["queued".to_string()]);
        let pending = HashSet::from(["pending".to_string()]);

        assert!(!can_enqueue_runtime_watch_bootstrap_task(
            "syncing", &syncing, &queued, &pending
        ));
        assert!(!can_enqueue_runtime_watch_bootstrap_task(
            "queued", &syncing, &queued, &pending
        ));
        assert!(!can_enqueue_runtime_watch_bootstrap_task(
            "pending", &syncing, &queued, &pending
        ));
        assert!(can_enqueue_runtime_watch_bootstrap_task(
            "eligible", &syncing, &queued, &pending
        ));
    }

    #[tokio::test]
    async fn test_enqueue_runtime_watch_bootstrap_tasks_enqueues_only_eligible_tasks() {
        let state = build_app_state();
        {
            let mut syncing = state.syncing_tasks.write().await;
            syncing.insert("syncing".to_string());
        }
        {
            let mut queued = state.queued_sync_tasks.write().await;
            queued.insert("queued".to_string());
        }
        {
            let mut queue = state.runtime_sync_queue.write().await;
            queue.push_back("queued".to_string());
        }
        {
            let mut pending = state.runtime_pending_sync_tasks.write().await;
            pending.insert("pending".to_string());
        }

        let task_ids = vec![
            "eligible".to_string(),
            "syncing".to_string(),
            "queued".to_string(),
            "pending".to_string(),
        ];

        let enqueued = enqueue_runtime_watch_bootstrap_tasks(&task_ids, &state).await;
        assert_eq!(enqueued, vec!["eligible".to_string()]);

        let queue = state.runtime_sync_queue.read().await;
        assert_eq!(
            queue.iter().cloned().collect::<Vec<_>>(),
            vec!["queued".to_string(), "eligible".to_string()]
        );
        drop(queue);

        let queued = state.queued_sync_tasks.read().await;
        assert!(queued.contains("eligible"));
        assert!(queued.contains("queued"));
        assert!(!queued.contains("syncing"));
        assert!(!queued.contains("pending"));
    }

    #[tokio::test]
    async fn test_runtime_watch_bootstrap_tasks_skip_syncing_queued_pending_even_after_remount_restart(
    ) {
        let state = build_app_state();
        let stale_mount = tempdir().unwrap();
        let eligible_root = stale_mount.path().join("eligible");
        let syncing_root = stale_mount.path().join("syncing");
        let queued_root = stale_mount.path().join("queued");
        let pending_root = stale_mount.path().join("pending");
        std::fs::create_dir_all(&eligible_root).unwrap();
        std::fs::create_dir_all(&syncing_root).unwrap();
        std::fs::create_dir_all(&queued_root).unwrap();
        std::fs::create_dir_all(&pending_root).unwrap();

        let desired_sources = HashMap::from([
            (
                "eligible".to_string(),
                "[DISK_UUID:eligible-disk]/DCIM".to_string(),
            ),
            (
                "syncing".to_string(),
                "[DISK_UUID:syncing-disk]/DCIM".to_string(),
            ),
            (
                "queued".to_string(),
                "[DISK_UUID:queued-disk]/DCIM".to_string(),
            ),
            (
                "pending".to_string(),
                "[DISK_UUID:pending-disk]/DCIM".to_string(),
            ),
        ]);
        let managed_sources = desired_sources.clone();
        let watching_now = HashSet::from([
            "eligible".to_string(),
            "syncing".to_string(),
            "queued".to_string(),
            "pending".to_string(),
        ]);
        let watching_source_paths = HashMap::from([
            (
                "eligible".to_string(),
                eligible_root.to_string_lossy().to_string(),
            ),
            (
                "syncing".to_string(),
                syncing_root.to_string_lossy().to_string(),
            ),
            (
                "queued".to_string(),
                queued_root.to_string_lossy().to_string(),
            ),
            (
                "pending".to_string(),
                pending_root.to_string_lossy().to_string(),
            ),
        ]);

        drop(stale_mount);

        {
            let mut syncing = state.syncing_tasks.write().await;
            syncing.insert("syncing".to_string());
        }
        {
            let mut queued = state.queued_sync_tasks.write().await;
            queued.insert("queued".to_string());
        }
        {
            let mut queue = state.runtime_sync_queue.write().await;
            queue.push_back("queued".to_string());
        }
        {
            let mut pending = state.runtime_pending_sync_tasks.write().await;
            pending.insert("pending".to_string());
        }

        let restart_task_ids = runtime_watch_restart_task_ids(
            &desired_sources,
            &managed_sources,
            &watching_now,
            &watching_source_paths,
        );

        assert_eq!(
            restart_task_ids,
            vec![
                "eligible".to_string(),
                "pending".to_string(),
                "queued".to_string(),
                "syncing".to_string(),
            ]
        );

        let enqueued = enqueue_runtime_watch_bootstrap_tasks(&restart_task_ids, &state).await;
        assert_eq!(enqueued, vec!["eligible".to_string()]);
    }

    #[test]
    fn test_resolve_runtime_exclude_patterns_deduplicates_preserving_order() {
        let task = RuntimeSyncTask {
            id: "task-1".to_string(),
            name: "task-1".to_string(),
            source: "/tmp/source".to_string(),
            extra_sources: Vec::new(),
            target: "/tmp/target".to_string(),
            checksum_mode: false,
            watch_mode: true,
            auto_unmount: false,
            verify_after_copy: true,
            exclusion_sets: vec!["set-a".to_string(), "set-b".to_string()],
            save_rule_id: None,
        };

        let sets = vec![
            RuntimeExclusionSet {
                id: "set-a".to_string(),
                name: "Set A".to_string(),
                patterns: vec![
                    "dist".to_string(),
                    "build".to_string(),
                    "coverage".to_string(),
                ],
            },
            RuntimeExclusionSet {
                id: "set-b".to_string(),
                name: "Set B".to_string(),
                patterns: vec![
                    "build".to_string(),
                    "coverage".to_string(),
                    ".cache".to_string(),
                ],
            },
        ];

        let resolved = resolve_runtime_exclude_patterns(&task, &sets);
        assert_eq!(
            resolved,
            vec![
                "dist".to_string(),
                "build".to_string(),
                "coverage".to_string(),
                ".cache".to_string()
            ]
        );
    }

    #[test]
    fn test_runtime_find_watch_task_filters_non_watch_tasks() {
        let tasks = vec![
            build_runtime_task("watch-off", "/src/off", false),
            build_runtime_task("watch-on", "/src/on", true),
        ];

        assert!(runtime_find_watch_task(&tasks, "watch-off").is_none());
        assert!(runtime_find_watch_task(&tasks, "watch-on").is_some());
        assert!(runtime_find_watch_task(&tasks, "missing").is_none());
    }

    #[test]
    fn test_runtime_get_state_internal_returns_syncing_tasks() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let state = build_app_state();

        rt.block_on(async {
            {
                let mut syncing = state.syncing_tasks.write().await;
                syncing.insert("task-1".to_string());
                syncing.insert("task-2".to_string());
            }

            let runtime_state = runtime_get_state_internal(&state).await;
            let syncing: HashSet<String> = runtime_state.syncing_tasks.into_iter().collect();

            assert!(runtime_state.watching_tasks.is_empty());
            assert!(syncing.contains("task-1"));
            assert!(syncing.contains("task-2"));
            assert_eq!(syncing.len(), 2);
        });
    }

    #[test]
    fn test_enqueue_runtime_sync_task_internal_defers_while_syncing() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let state = build_app_state();

        rt.block_on(async {
            {
                let mut syncing = state.syncing_tasks.write().await;
                syncing.insert("task-1".to_string());
            }

            let result = enqueue_runtime_sync_task_internal("task-1", &state).await;
            assert_eq!(result, RuntimeSyncEnqueueResult::DeferredWhileSyncing);

            let pending = state.runtime_pending_sync_tasks.read().await;
            assert!(pending.contains("task-1"));
            drop(pending);

            let queued = state.queued_sync_tasks.read().await;
            assert!(!queued.contains("task-1"));
            drop(queued);

            let queue = state.runtime_sync_queue.read().await;
            assert!(queue.is_empty());
        });
    }

    #[test]
    fn test_take_runtime_pending_sync_task_returns_true_once() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let state = build_app_state();

        rt.block_on(async {
            {
                let mut pending = state.runtime_pending_sync_tasks.write().await;
                pending.insert("task-1".to_string());
            }

            assert!(take_runtime_pending_sync_task("task-1", &state).await);
            assert!(!take_runtime_pending_sync_task("task-1", &state).await);
        });
    }

    #[test]
    fn test_dequeue_runtime_sync_task_keeps_queue_set_consistent() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let state = build_app_state();

        rt.block_on(async {
            {
                let mut queued = state.queued_sync_tasks.write().await;
                queued.insert("task-1".to_string());
            }
            {
                let mut queue = state.runtime_sync_queue.write().await;
                queue.push_back("task-1".to_string());
            }

            let next = dequeue_runtime_sync_task(&state).await;
            assert_eq!(next.as_deref(), Some("task-1"));

            let queued = state.queued_sync_tasks.read().await;
            assert!(!queued.contains("task-1"));
            drop(queued);

            let queue = state.runtime_sync_queue.read().await;
            assert!(queue.is_empty());
        });
    }

    #[test]
    fn test_remove_runtime_sync_task_state_clears_pending_queue_and_set() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let state = build_app_state();

        rt.block_on(async {
            {
                let mut pending = state.runtime_pending_sync_tasks.write().await;
                pending.insert("task-1".to_string());
            }
            {
                let mut queued = state.queued_sync_tasks.write().await;
                queued.insert("task-1".to_string());
            }
            {
                let mut queue = state.runtime_sync_queue.write().await;
                queue.push_back("task-1".to_string());
                queue.push_back("task-2".to_string());
            }

            remove_runtime_sync_task_state("task-1", &state).await;

            let pending = state.runtime_pending_sync_tasks.read().await;
            assert!(!pending.contains("task-1"));
            drop(pending);

            let queued = state.queued_sync_tasks.read().await;
            assert!(!queued.contains("task-1"));
            drop(queued);

            let queue = state.runtime_sync_queue.read().await;
            assert_eq!(
                queue.iter().cloned().collect::<Vec<_>>(),
                vec!["task-2".to_string()]
            );
        });
    }

    #[tokio::test]
    async fn test_cancel_operation_internal_cancels_dry_run_token() {
        let state = build_app_state();
        let token = CancellationToken::new();

        {
            let mut tokens = state.dry_run_cancel_tokens.write().await;
            tokens.insert("task-1".to_string(), token.clone());
        }

        let cancelled =
            cancel_operation_internal("task-1", CancelOperationType::DryRun, &state).await;
        assert!(cancelled);
        assert!(token.is_cancelled());
    }

    #[tokio::test]
    async fn test_cancel_operation_internal_cancels_sync_token() {
        let state = build_app_state();
        let token = CancellationToken::new();

        {
            let mut tokens = state.cancel_tokens.write().await;
            tokens.insert("task-1".to_string(), token.clone());
        }

        let cancelled =
            cancel_operation_internal("task-1", CancelOperationType::Sync, &state).await;
        assert!(cancelled);
        assert!(token.is_cancelled());
    }

    #[test]
    fn test_validate_runtime_tasks_allows_distinct_sources_and_targets() {
        let tasks = vec![
            build_runtime_task_with_paths("a", "/src/a", "/dst/a", false),
            build_runtime_task_with_paths("b", "/src/b", "/dst/b", false),
        ];

        assert!(validate_runtime_tasks(&tasks).is_ok());
    }

    #[test]
    fn test_validate_runtime_tasks_rejects_duplicate_targets() {
        let tasks = vec![
            build_runtime_task_with_paths("a", "/src/a", "/dst/shared", false),
            build_runtime_task_with_paths("b", "/src/b", "/dst/shared", false),
        ];

        let result = validate_runtime_tasks(&tasks);
        assert!(result.is_err());
        assert!(result
            .err()
            .unwrap_or_default()
            .contains("Target path conflict"));
    }

    #[test]
    fn test_validate_runtime_tasks_rejects_target_subdirectory_conflict() {
        let tasks = vec![
            build_runtime_task_with_paths("a", "/src/a", "/dst/root", false),
            build_runtime_task_with_paths("b", "/src/b", "/dst/root/child", false),
        ];

        let result = validate_runtime_tasks(&tasks);
        assert!(result.is_err());
        assert!(result
            .err()
            .unwrap_or_default()
            .contains("Target path conflict"));
    }

    #[test]
    fn test_orphan_target_conflict_helper_returns_duplicate_target_for_selected_task() {
        let tasks = vec![
            build_runtime_task_with_paths("a", "/src/a", "/dst/shared", false),
            build_runtime_task_with_paths("b", "/src/b", "/dst/shared", false),
        ];

        let issue = find_runtime_orphan_target_conflict_issue("b", &tasks)
            .expect("helper should not error")
            .expect("selected task should be blocked");

        assert_eq!(issue.code, RuntimeTaskValidationCode::DuplicateTarget);
        assert_eq!(issue.task_id.as_deref(), Some("b"));
        assert_eq!(issue.conflicting_task_ids, vec!["a".to_string()]);
    }

    #[test]
    fn test_orphan_target_conflict_helper_returns_nested_target_for_selected_task() {
        let tasks = vec![
            build_runtime_task_with_paths("a", "/src/a", "/dst/root", false),
            build_runtime_task_with_paths("b", "/src/b", "/dst/root/child", false),
        ];

        let issue = find_runtime_orphan_target_conflict_issue("b", &tasks)
            .expect("helper should not error")
            .expect("selected task should be blocked");

        assert_eq!(issue.code, RuntimeTaskValidationCode::TargetSubdirConflict);
        assert_eq!(issue.task_id.as_deref(), Some("b"));
        assert_eq!(issue.conflicting_task_ids, vec!["a".to_string()]);
    }

    #[test]
    fn test_orphan_target_conflict_helper_ignores_unrelated_task_conflicts() {
        let tasks = vec![
            build_runtime_task_with_paths("a", "/src/a", "/dst/root", false),
            build_runtime_task_with_paths("b", "/src/b", "/dst/root/child", false),
            build_runtime_task_with_paths("c", "/src/c", "/dst/isolated", false),
        ];

        let issue = find_runtime_orphan_target_conflict_issue("c", &tasks)
            .expect("helper should not error");

        assert!(issue.is_none());
    }

    #[tokio::test]
    async fn test_find_orphan_files_internal_rejects_selected_task_target_conflict() {
        let state = build_app_state();
        state
            .config_store
            .save_tasks(&[
                SyncTaskRecord {
                    id: "task-a".to_string(),
                    name: "Task A".to_string(),
                    source: "/src/a".to_string(),
                    target: "/dst/shared".to_string(),
                    source_bookmark: None,
                    source_network_mount: None,
                    target_bookmark: None,
                    target_network_mount: None,
                    checksum_mode: false,
                    verify_after_copy: true,
                    exclusion_sets: Vec::new(),
                    watch_mode: false,
                    auto_unmount: false,
                    source_type: Some(SourceType::Path),
                    source_uuid: None,
                    source_uuid_type: None,
                    source_sub_path: None,
                    source_identity: None,
                    recurring_schedules: Vec::new(),
                    save_rule_id: None,
                    extra_sources: Default::default(),
                    skip_previously_copied: false,
                },
                SyncTaskRecord {
                    id: "task-b".to_string(),
                    name: "Task B".to_string(),
                    source: "/src/b".to_string(),
                    target: "/dst/shared".to_string(),
                    source_bookmark: None,
                    source_network_mount: None,
                    target_bookmark: None,
                    target_network_mount: None,
                    checksum_mode: false,
                    verify_after_copy: true,
                    exclusion_sets: Vec::new(),
                    watch_mode: false,
                    auto_unmount: false,
                    source_type: Some(SourceType::Path),
                    source_uuid: None,
                    source_uuid_type: None,
                    source_sub_path: None,
                    source_identity: None,
                    recurring_schedules: Vec::new(),
                    save_rule_id: None,
                    extra_sources: Default::default(),
                    skip_previously_copied: false,
                },
            ])
            .expect("tasks should save");

        let result = find_orphan_files_internal(
            "task-b".to_string(),
            PathBuf::from("/src/b"),
            PathBuf::from("/dst/shared"),
            Vec::new(),
            None,
            &state,
            None,
        )
        .await;

        assert!(result.is_err());
        assert!(result
            .err()
            .unwrap_or_default()
            .contains("Orphan scan blocked"));
    }

    #[test]
    fn test_resolve_task_run_sources_skips_any_missing_card_and_requires_all_for_orphans() {
        let root = tempfile::TempDir::new().expect("temp dir");
        let card_a = root.path().join("card-a-not-mounted");
        let card_b = root.path().join("card-b");
        let card_c = root.path().join("card-c");
        let target = root.path().join("archive");
        std::fs::create_dir_all(&card_b).expect("card b");
        std::fs::create_dir_all(&card_c).expect("card c");

        let extra = |path: &std::path::Path| crate::config_store::ExtraSourceRecord {
            source: path.to_string_lossy().to_string(),
            source_bookmark: None,
            source_type: Some(crate::config_store::SourceType::Path),
            source_uuid: None,
            source_uuid_type: None,
            source_sub_path: None,
            source_identity: None,
        };
        let mut task = build_uuid_task("multi", SourceUuidType::Disk, "slot-a", "/", None);
        let card_a_source = card_a.to_string_lossy().to_string();
        task.source = card_a_source.clone();
        task.extra_sources = vec![extra(&card_b), extra(&card_c)];

        // 첫 번째 카드가 빠져도 연결된 첫 카드(b)가 기본 소스가 되고 순서는 유지된다.
        let resolved = resolve_task_run_sources(&task, &card_a_source, &target, false)
            .expect("missing first source should be skipped");
        assert_eq!(resolved.primary, card_b);
        assert_eq!(resolved.primary_position, 1);
        assert_eq!(resolved.extras.len(), 1);
        assert_eq!(resolved.extras[0].position, 2);
        assert_eq!(resolved.extras[0].path, card_c);
        assert_eq!(resolved.skipped, vec![card_a_source.clone()]);

        let error = resolve_task_run_sources(&task, &card_a_source, &target, true)
            .expect_err("orphan flows need every source");
        assert!(error.starts_with("Source not connected:"));

        task.extra_sources = Vec::new();
        let error = resolve_task_run_sources(&task, &card_a_source, &target, false)
            .expect_err("no connected source at all");
        assert!(error.starts_with("Source not connected:"));

        let b_source = card_b.to_string_lossy().to_string();
        std::fs::create_dir_all(card_b.join("DCIM")).expect("nested dir");
        task.extra_sources = vec![extra(&card_b.join("DCIM"))];
        assert!(resolve_task_run_sources(&task, &b_source, &target, false).is_err());

        std::fs::create_dir_all(&target).expect("target");
        task.extra_sources = vec![extra(&target)];
        assert!(resolve_task_run_sources(&task, &b_source, &target, false).is_err());
    }

    #[test]
    fn test_runtime_validation_checks_every_source_of_a_multi_source_task() {
        let mut task = build_runtime_task_with_paths("a", "/cards/a", "/archive", false);
        task.extra_sources = vec!["/cards/b".to_string()];
        assert!(validate_runtime_tasks(std::slice::from_ref(&task)).is_ok());
        assert!(find_runtime_task_validation_issue(std::slice::from_ref(&task)).is_none());

        let mut target_overlap = task.clone();
        target_overlap.extra_sources = vec!["/archive/inbox".to_string()];
        let issue = find_runtime_task_validation_issue(std::slice::from_ref(&target_overlap))
            .expect("extra source inside target should be rejected");
        assert_eq!(issue.code, RuntimeTaskValidationCode::SourceTargetOverlap);
        assert_eq!(issue.source.as_deref(), Some("/archive/inbox"));
        assert!(validate_runtime_tasks(&[target_overlap]).is_err());

        let mut source_overlap = task.clone();
        source_overlap.extra_sources = vec!["/cards/a/DCIM".to_string()];
        let issue = find_runtime_task_validation_issue(std::slice::from_ref(&source_overlap))
            .expect("nested sources should be rejected");
        assert_eq!(issue.code, RuntimeTaskValidationCode::SourceSourceOverlap);
        assert!(validate_runtime_tasks(&[source_overlap]).is_err());
    }

    #[test]
    fn test_watch_chain_edge_uses_any_source_of_downstream_task() {
        let upstream = build_runtime_task_with_paths("up", "/cards/a", "/ingest", true);
        let mut downstream = build_runtime_task_with_paths("down", "/other", "/nas", true);
        downstream.extra_sources = vec!["/ingest".to_string()];
        let validated =
            build_validated_runtime_tasks(&[upstream, downstream]).expect("tasks should validate");
        let upstreams = build_runtime_watch_upstreams(&validated);
        assert!(upstreams.get("down").is_some_and(|ids| ids.contains("up")));
    }

    #[test]
    fn test_validate_runtime_tasks_rejects_same_task_source_target_overlap() {
        let tasks = vec![build_runtime_task_with_paths(
            "a",
            "/data/source",
            "/data/source/sub",
            false,
        )];

        let result = validate_runtime_tasks(&tasks);
        assert!(result.is_err());
        assert!(result
            .err()
            .unwrap_or_default()
            .contains("overlapping source/target"));
    }

    #[test]
    fn test_validate_runtime_tasks_allows_one_way_watch_chain() {
        let tasks = vec![
            build_runtime_task_with_paths("a", "/sdcard", "/camera/a7cr", true),
            build_runtime_task_with_paths("b", "/camera", "/nas/camera", true),
        ];

        assert!(validate_runtime_tasks(&tasks).is_ok());
    }

    #[test]
    fn test_validate_runtime_tasks_rejects_watch_cycle() {
        let tasks = vec![
            build_runtime_task_with_paths("a", "/watch/a", "/watch/b/import", true),
            build_runtime_task_with_paths("b", "/watch/b", "/watch/a/export", true),
        ];

        let result = validate_runtime_tasks(&tasks);
        assert!(result.is_err());
        assert!(result
            .err()
            .unwrap_or_default()
            .contains("Watch cycle detected"));
    }

    #[test]
    fn test_validate_runtime_tasks_allows_manual_target_inside_watched_source() {
        let tasks = vec![
            build_runtime_task_with_paths("watch-a", "/media/incoming", "/backup/watch-a", true),
            build_runtime_task_with_paths(
                "manual-b",
                "/src/manual",
                "/media/incoming/export",
                false,
            ),
        ];

        assert!(validate_runtime_tasks(&tasks).is_ok());
    }

    #[test]
    fn test_validate_runtime_tasks_allows_new_uuid_tokens() {
        let tasks = vec![
            build_runtime_task_with_paths("disk", "[DISK_UUID:disk-a]/DCIM", "/dst/disk", false),
            build_runtime_task_with_paths(
                "volume",
                "[VOLUME_UUID:volume-a]/DCIM",
                "/dst/volume",
                false,
            ),
            build_runtime_task_with_paths("legacy", "[UUID:legacy-a]/DCIM", "/dst/legacy", false),
        ];

        assert!(validate_runtime_tasks(&tasks).is_ok());
    }

    #[test]
    fn test_parse_uuid_source_path_handles_token_variants() {
        let disk = parse_uuid_source_path("[DISK_UUID:disk-a]/DCIM/100");
        assert!(disk.is_some());
        let disk = disk.unwrap();
        assert_eq!(disk.uuid, "disk-a");
        assert_eq!(disk.sub_path, "/DCIM/100");

        let volume = parse_uuid_source_path("[VOLUME_UUID:volume-a]/MOV");
        assert!(volume.is_some());
        let volume = volume.unwrap();
        assert_eq!(volume.uuid, "volume-a");
        assert_eq!(volume.sub_path, "/MOV");

        let legacy = parse_uuid_source_path("[UUID:legacy-a]/RAW");
        assert!(legacy.is_some());
        let legacy = legacy.unwrap();
        assert_eq!(legacy.uuid, "legacy-a");
        assert_eq!(legacy.sub_path, "/RAW");

        let sd_card = parse_uuid_source_path("[SD_CARD_CID:39:MTG2c:17826466]/DCIM");
        let sd_card = sd_card.expect("SD card CID token should parse");
        assert_eq!(sd_card.uuid, "39:MTG2c:17826466");
        assert_eq!(sd_card.sub_path, "/DCIM");
    }

    #[test]
    fn test_parse_uuid_source_path_edge_cases() {
        let empty_uuid = parse_uuid_source_path("[DISK_UUID:]/DCIM");
        assert!(empty_uuid.is_some());
        let empty_uuid = empty_uuid.unwrap();
        assert_eq!(empty_uuid.uuid, "");
        assert_eq!(empty_uuid.sub_path, "/DCIM");

        assert!(parse_uuid_source_path("[DISK_UUID:abc/without-bracket").is_none());
        assert!(parse_uuid_source_path("[CUSTOM_UUID:abc]/DCIM").is_none());
    }

    #[test]
    fn test_find_runtime_task_validation_issue_returns_source_target_overlap_metadata() {
        let tasks = vec![build_runtime_task_with_paths(
            "a",
            "/data/source",
            "/data/source/sub",
            false,
        )];

        let issue = find_runtime_task_validation_issue(&tasks).expect("expected issue");
        assert_eq!(issue.code, RuntimeTaskValidationCode::SourceTargetOverlap);
        assert_eq!(issue.task_id.as_deref(), Some("a"));
        assert_eq!(issue.task_name.as_deref(), Some("task-a"));
        assert_eq!(issue.source.as_deref(), Some("/data/source"));
        assert_eq!(issue.target.as_deref(), Some("/data/source/sub"));
        assert!(issue.conflicting_task_ids.is_empty());
    }

    #[test]
    fn test_find_runtime_task_validation_issue_distinguishes_duplicate_target_and_subdir_conflict()
    {
        let duplicate_target_tasks = vec![
            build_runtime_task_with_paths("a", "/src/a", "/dst/shared", false),
            build_runtime_task_with_paths("b", "/src/b", "/dst/shared", false),
        ];
        let duplicate_issue =
            find_runtime_task_validation_issue(&duplicate_target_tasks).expect("duplicate issue");
        assert_eq!(
            duplicate_issue.code,
            RuntimeTaskValidationCode::DuplicateTarget
        );
        assert_eq!(duplicate_issue.task_id.as_deref(), Some("a"));
        assert_eq!(duplicate_issue.conflicting_task_ids, vec!["b".to_string()]);

        let nested_target_tasks = vec![
            build_runtime_task_with_paths("a", "/src/a", "/dst/root", false),
            build_runtime_task_with_paths("b", "/src/b", "/dst/root/child", false),
        ];
        let nested_issue =
            find_runtime_task_validation_issue(&nested_target_tasks).expect("nested issue");
        assert_eq!(
            nested_issue.code,
            RuntimeTaskValidationCode::TargetSubdirConflict
        );
        assert_eq!(nested_issue.task_id.as_deref(), Some("a"));
        assert_eq!(nested_issue.conflicting_task_ids, vec!["b".to_string()]);
    }

    #[test]
    fn test_find_runtime_watch_cycle_detects_longer_cycle() {
        let tasks = vec![
            build_runtime_task_with_paths("a", "/watch/a", "/watch/b/in", true),
            build_runtime_task_with_paths("b", "/watch/b", "/watch/c/in", true),
            build_runtime_task_with_paths("c", "/watch/c", "/watch/a/in", true),
        ];

        let validated = build_validated_runtime_tasks(&tasks).unwrap();
        let cycle = find_runtime_watch_cycle(&validated);
        assert!(cycle.is_some());
    }

    #[tokio::test]
    async fn test_mark_downstream_watch_tasks_settle_for_manual_target_overlap() {
        let state = build_app_state();
        {
            let mut runtime_config = state.runtime_config.write().await;
            runtime_config.tasks = vec![
                build_runtime_task_with_paths(
                    "watch-a",
                    "/media/incoming",
                    "/backup/watch-a",
                    true,
                ),
                build_runtime_task_with_paths(
                    "manual-b",
                    "/src/manual",
                    "/media/incoming/export",
                    false,
                ),
            ];
        }

        mark_downstream_watch_tasks_settle_for_target("/media/incoming/export", &state).await;

        let settle = state.runtime_chain_settle_until.read().await;
        assert!(settle.get("watch-a").is_some());
    }

    #[tokio::test]
    async fn test_finish_runtime_producer_failure_blocks_downstream_before_removal() {
        let state = build_app_state();

        {
            let mut runtime_config = state.runtime_config.write().await;
            runtime_config.tasks = vec![
                build_runtime_task_with_paths(
                    "watch-a",
                    "/media/incoming",
                    "/backup/watch-a",
                    true,
                ),
                build_runtime_task_with_paths(
                    "manual-b",
                    "/src/manual",
                    "/media/incoming/export",
                    false,
                ),
            ];
        }

        {
            let mut queued = state.queued_sync_tasks.write().await;
            queued.insert("watch-a".to_string());
        }
        {
            let mut queue = state.runtime_sync_queue.write().await;
            queue.push_back("watch-a".to_string());
        }
        {
            let mut pending = state.runtime_pending_sync_tasks.write().await;
            pending.insert("watch-a".to_string());
        }
        {
            let mut producers = state.runtime_active_producers.write().await;
            producers.insert(
                "sync:manual:task-b".to_string(),
                RuntimeActiveProducer {
                    producer_id: "sync:manual:task-b".to_string(),
                    kind: RuntimeProducerKind::ManualSync,
                    target_key: "/media/incoming/export".to_string(),
                },
            );
        }

        finish_runtime_producer(
            "sync:manual:task-b",
            "/media/incoming/export",
            false,
            None,
            &state,
        )
        .await;

        let queued = state.queued_sync_tasks.read().await;
        assert!(!queued.contains("watch-a"));
        drop(queued);

        let queue = state.runtime_sync_queue.read().await;
        assert!(!queue.iter().any(|task_id| task_id == "watch-a"));
        drop(queue);

        let pending = state.runtime_pending_sync_tasks.read().await;
        assert!(!pending.contains("watch-a"));
        drop(pending);

        let settle = state.runtime_chain_settle_until.read().await;
        assert!(settle.get("watch-a").is_none());
        drop(settle);

        let producers = state.runtime_active_producers.read().await;
        assert!(!producers.contains_key("sync:manual:task-b"));
    }

    #[tokio::test]
    async fn test_finish_runtime_producer_success_marks_settle_before_removal() {
        let state = build_app_state();

        {
            let mut runtime_config = state.runtime_config.write().await;
            runtime_config.tasks = vec![
                build_runtime_task_with_paths(
                    "watch-a",
                    "/media/incoming",
                    "/backup/watch-a",
                    true,
                ),
                build_runtime_task_with_paths(
                    "manual-b",
                    "/src/manual",
                    "/media/incoming/export",
                    false,
                ),
            ];
        }

        {
            let mut queued = state.queued_sync_tasks.write().await;
            queued.insert("watch-a".to_string());
        }
        {
            let mut queue = state.runtime_sync_queue.write().await;
            queue.push_back("watch-a".to_string());
        }
        {
            let mut pending = state.runtime_pending_sync_tasks.write().await;
            pending.insert("watch-a".to_string());
        }
        {
            let mut producers = state.runtime_active_producers.write().await;
            producers.insert(
                "sync:manual:task-b".to_string(),
                RuntimeActiveProducer {
                    producer_id: "sync:manual:task-b".to_string(),
                    kind: RuntimeProducerKind::ManualSync,
                    target_key: "/media/incoming/export".to_string(),
                },
            );
        }

        finish_runtime_producer(
            "sync:manual:task-b",
            "/media/incoming/export",
            true,
            None,
            &state,
        )
        .await;

        let queued = state.queued_sync_tasks.read().await;
        assert!(queued.contains("watch-a"));
        drop(queued);

        let queue = state.runtime_sync_queue.read().await;
        assert!(queue.iter().any(|task_id| task_id == "watch-a"));
        drop(queue);

        let pending = state.runtime_pending_sync_tasks.read().await;
        assert!(pending.contains("watch-a"));
        drop(pending);

        let settle = state.runtime_chain_settle_until.read().await;
        assert!(settle.get("watch-a").is_some());
        drop(settle);

        let producers = state.runtime_active_producers.read().await;
        assert!(!producers.contains_key("sync:manual:task-b"));
    }

    #[test]
    fn test_validate_runtime_tasks_allows_manual_target_inside_watch_source() {
        let tasks = vec![
            build_runtime_task_with_paths("watch-a", "/media/incoming", "/backup/watch-a", true),
            build_runtime_task_with_paths(
                "manual-b",
                "/src/manual",
                "/media/incoming/export",
                false,
            ),
        ];

        assert!(validate_runtime_tasks(&tasks).is_ok());
    }

    #[test]
    fn test_validate_runtime_tasks_rejects_two_node_watch_cycle() {
        let tasks = vec![
            build_runtime_task_with_paths("a", "/src/a", "/loop/target", true),
            build_runtime_task_with_paths("b", "/loop/target/inbound", "/src/a/return", true),
        ];

        let result = validate_runtime_tasks(&tasks);
        assert!(result.is_err());
        assert!(result
            .err()
            .unwrap_or_default()
            .contains("Watch cycle detected"));
    }

    #[test]
    fn test_validate_runtime_tasks_rejects_longer_watch_cycle() {
        let tasks = vec![
            build_runtime_task_with_paths("a", "/src/a", "/chain/b", true),
            build_runtime_task_with_paths("b", "/chain/b/in", "/chain/c", true),
            build_runtime_task_with_paths("c", "/chain/c/in", "/src/a/back", true),
        ];

        let result = validate_runtime_tasks(&tasks);
        assert!(result.is_err());
        assert!(result
            .err()
            .unwrap_or_default()
            .contains("Watch cycle detected"));
    }

    #[test]
    fn test_find_runtime_task_validation_issue_returns_watch_cycle_metadata() {
        let tasks = vec![
            build_runtime_task_with_paths("a", "/src/a", "/chain/b", true),
            build_runtime_task_with_paths("b", "/chain/b/in", "/chain/c", true),
            build_runtime_task_with_paths("c", "/chain/c/in", "/src/a/back", true),
        ];

        let issue = find_runtime_task_validation_issue(&tasks).expect("cycle issue");
        assert_eq!(issue.code, RuntimeTaskValidationCode::WatchCycle);
        let mut involved_ids = issue.conflicting_task_ids.clone();
        if let Some(task_id) = issue.task_id.clone() {
            involved_ids.push(task_id);
        }
        involved_ids.sort();
        assert_eq!(
            involved_ids,
            vec!["a".to_string(), "b".to_string(), "c".to_string()]
        );
    }

    #[test]
    fn test_validate_runtime_tasks_allows_case_insensitive_parent_child_watch_chain() {
        let tasks = vec![
            build_runtime_task_with_paths(
                "photo-save",
                "[VOLUME_UUID:07497716-6027-3FE9-B418-6BEA262C702F1]/",
                "/VoLumes/EV0990/Camera/a7cr",
                true,
            ),
            build_runtime_task_with_paths(
                "camera-nas",
                "/Volumes/ev0990/camera",
                "/Volumes/kimjeongjin/camera",
                true,
            ),
        ];

        assert!(validate_runtime_tasks(&tasks).is_ok());
    }

    #[test]
    fn test_select_runtime_dispatch_candidate_blocks_active_manual_producer() {
        let queue = VecDeque::from([String::from("watch-a")]);
        let queued_set = HashSet::from([String::from("watch-a")]);
        let syncing = HashSet::new();
        let watch_upstreams = HashMap::new();
        let source_keys = HashMap::from([(
            String::from("watch-a"),
            vec![String::from("/media/incoming")],
        )]);
        let active_producers = HashMap::from([(
            String::from("sync:manual:task-b"),
            RuntimeActiveProducer {
                producer_id: String::from("sync:manual:task-b"),
                kind: RuntimeProducerKind::ManualSync,
                target_key: String::from("/media/incoming/export"),
            },
        )]);
        let settle_until = HashMap::new();

        let selection = select_runtime_dispatch_candidate(RuntimeDispatchContext {
            queue: &queue,
            queued_set: &queued_set,
            syncing_tasks: &syncing,
            watch_upstreams: &watch_upstreams,
            source_keys: &source_keys,
            active_producers: &active_producers,
            settle_until: &settle_until,
            now: Instant::now(),
        });

        assert!(selection.candidate_task_id.is_none());
        assert!(selection.next_deadline.is_none());
    }

    #[test]
    fn test_select_runtime_dispatch_candidate_blocks_active_conflict_producer() {
        let queue = VecDeque::from([String::from("watch-a")]);
        let queued_set = HashSet::from([String::from("watch-a")]);
        let syncing = HashSet::new();
        let watch_upstreams = HashMap::new();
        let source_keys = HashMap::from([(
            String::from("watch-a"),
            vec![String::from("/media/incoming")],
        )]);
        let active_producers = HashMap::from([(
            String::from("conflict:force-copy:session-1:item-1"),
            RuntimeActiveProducer {
                producer_id: String::from("conflict:force-copy:session-1:item-1"),
                kind: RuntimeProducerKind::ConflictForceCopy,
                target_key: String::from("/media/incoming/export/file.jpg"),
            },
        )]);

        let selection = select_runtime_dispatch_candidate(RuntimeDispatchContext {
            queue: &queue,
            queued_set: &queued_set,
            syncing_tasks: &syncing,
            watch_upstreams: &watch_upstreams,
            source_keys: &source_keys,
            active_producers: &active_producers,
            settle_until: &HashMap::new(),
            now: Instant::now(),
        });

        assert!(selection.candidate_task_id.is_none());
    }

    #[test]
    fn test_select_runtime_dispatch_candidate_waits_for_settle_then_runs() {
        let queue = VecDeque::from([String::from("watch-a"), String::from("watch-b")]);
        let queued_set = HashSet::from([String::from("watch-a"), String::from("watch-b")]);
        let syncing = HashSet::new();
        let watch_upstreams = HashMap::new();
        let source_keys = HashMap::from([
            (
                String::from("watch-a"),
                vec![String::from("/media/incoming")],
            ),
            (String::from("watch-b"), vec![String::from("/other/source")]),
        ]);
        let active_producers = HashMap::new();
        let future_deadline = Instant::now() + Duration::from_millis(200);
        let settle_until = HashMap::from([(String::from("watch-a"), future_deadline)]);

        let selection = select_runtime_dispatch_candidate(RuntimeDispatchContext {
            queue: &queue,
            queued_set: &queued_set,
            syncing_tasks: &syncing,
            watch_upstreams: &watch_upstreams,
            source_keys: &source_keys,
            active_producers: &active_producers,
            settle_until: &settle_until,
            now: Instant::now(),
        });

        assert_eq!(selection.candidate_task_id.as_deref(), Some("watch-b"));
        assert_eq!(selection.next_deadline, Some(future_deadline));

        let selection_after = select_runtime_dispatch_candidate(RuntimeDispatchContext {
            queue: &VecDeque::from([String::from("watch-a")]),
            queued_set: &HashSet::from([String::from("watch-a")]),
            syncing_tasks: &HashSet::new(),
            watch_upstreams: &HashMap::new(),
            source_keys: &HashMap::from([(
                String::from("watch-a"),
                vec![String::from("/media/incoming")],
            )]),
            active_producers: &HashMap::new(),
            settle_until: &HashMap::from([(
                String::from("watch-a"),
                Instant::now() - Duration::from_millis(1),
            )]),
            now: Instant::now(),
        });

        assert_eq!(
            selection_after.candidate_task_id.as_deref(),
            Some("watch-a")
        );
    }

    #[test]
    fn test_select_runtime_dispatch_candidate_blocks_queued_watch_upstream() {
        let tasks = vec![
            build_runtime_task_with_paths("watch-a", "/sdcard", "/camera/a7cr", true),
            build_runtime_task_with_paths("watch-b", "/camera", "/nas/camera", true),
        ];
        let validated = build_validated_runtime_tasks(&tasks).unwrap();
        let upstreams = build_runtime_watch_upstreams(&validated);
        let queue = VecDeque::from([String::from("watch-b"), String::from("watch-a")]);
        let queued_set = HashSet::from([String::from("watch-b"), String::from("watch-a")]);
        let syncing = HashSet::new();
        let source_keys = HashMap::from([
            (String::from("watch-a"), vec![String::from("/sdcard")]),
            (String::from("watch-b"), vec![String::from("/camera")]),
        ]);

        let selection = select_runtime_dispatch_candidate(RuntimeDispatchContext {
            queue: &queue,
            queued_set: &queued_set,
            syncing_tasks: &syncing,
            watch_upstreams: &upstreams,
            source_keys: &source_keys,
            active_producers: &HashMap::new(),
            settle_until: &HashMap::new(),
            now: Instant::now(),
        });

        assert_eq!(selection.candidate_task_id.as_deref(), Some("watch-a"));
    }

    #[test]
    fn test_sd_card_task_with_mounted_card_needs_no_recommendation() {
        let task = build_uuid_task(
            "task-1",
            SourceUuidType::SdCard,
            "39:MTG2c:17826466",
            "/DCIM",
            None,
        );
        // 카메라 포맷으로 디스크/볼륨 UUID가 바뀌어도 CID가 같으면 소스를 찾는다.
        let mut card = build_volume("Untitled", "/Volumes/Untitled");
        card.disk_uuid = Some("disk-after-format".to_string());
        card.volume_uuid = Some("volume-after-format".to_string());
        card.sd_card_cid = Some("39:MTG2c:17826466".to_string());

        assert!(find_task_source_recommendation(&task, &[card]).is_none());
    }

    #[test]
    fn test_source_recommendation_proposes_sd_card_cid_after_format() {
        let task = build_uuid_task(
            "task-1",
            SourceUuidType::Volume,
            "volume-before-format",
            "/DCIM",
            Some(SourceIdentitySnapshot {
                sd_card_cid: Some("39:MTG2c:17826466".to_string()),
                ..SourceIdentitySnapshot::default()
            }),
        );
        let mut card = build_volume("Untitled", "/Volumes/Untitled");
        card.disk_uuid = Some("disk-after-format".to_string());
        card.volume_uuid = Some("volume-after-format".to_string());
        card.sd_card_cid = Some("39:MTG2c:17826466".to_string());
        let mut other = build_volume("Other", "/Volumes/Other");
        other.volume_uuid = Some("other-volume".to_string());
        other.sd_card_cid = Some("27:SMI00:1".to_string());

        let recommendation = find_task_source_recommendation(&task, &[other, card]).unwrap();
        assert_eq!(recommendation.proposed_uuid, "39:MTG2c:17826466");
        assert_eq!(recommendation.proposed_uuid_type, "sdcard");
        assert_eq!(
            recommendation.suggested_source,
            "[SD_CARD_CID:39:MTG2c:17826466]/DCIM"
        );
        assert_eq!(recommendation.confidence_label, "high");
        assert!(recommendation
            .evidence
            .iter()
            .any(|item| item == "SD card CID matched"));
    }

    #[test]
    fn test_refresh_uuid_source_identity_captures_sd_card_cid() {
        let mut task = build_uuid_task("task-1", SourceUuidType::Disk, "disk-a", "/", None);
        let mut card = build_volume("Untitled", "/Volumes/Untitled");
        card.disk_uuid = Some("disk-a".to_string());
        card.sd_card_cid = Some("39:MTG2c:17826466".to_string());

        refresh_uuid_source_identity(&mut task, &[card]);
        assert_eq!(
            task.source_identity
                .and_then(|identity| identity.sd_card_cid),
            Some("39:MTG2c:17826466".to_string())
        );
    }

    #[test]
    fn test_source_recommendation_matches_by_device_serial() {
        let task = build_uuid_task(
            "task-1",
            SourceUuidType::Disk,
            "missing-disk",
            "/DCIM",
            Some(SourceIdentitySnapshot {
                device_serial: Some("SERIAL-1".to_string()),
                ..SourceIdentitySnapshot::default()
            }),
        );
        let mut candidate = build_volume("Card A", "/Volumes/CardA");
        candidate.disk_uuid = Some("disk-new".to_string());
        candidate.device_serial = Some("SERIAL-1".to_string());

        let recommendation = find_task_source_recommendation(&task, &[candidate]).unwrap();
        assert_eq!(recommendation.proposed_uuid, "disk-new");
        assert_eq!(recommendation.proposed_uuid_type, "disk");
        assert_eq!(recommendation.confidence_label, "high");
        assert!(recommendation
            .evidence
            .iter()
            .any(|item| item == "device serial matched"));
    }

    #[test]
    fn test_source_recommendation_matches_by_device_guid() {
        let task = build_uuid_task(
            "task-1",
            SourceUuidType::Disk,
            "missing-disk",
            "/",
            Some(SourceIdentitySnapshot {
                device_guid: Some("GUID-1".to_string()),
                ..SourceIdentitySnapshot::default()
            }),
        );
        let mut candidate = build_volume("Card A", "/Volumes/CardA");
        candidate.disk_uuid = Some("disk-new".to_string());
        candidate.device_guid = Some("GUID-1".to_string());

        let recommendation = find_task_source_recommendation(&task, &[candidate]).unwrap();
        assert!(recommendation
            .evidence
            .iter()
            .any(|item| item == "device GUID matched"));
    }

    #[test]
    fn test_source_recommendation_matches_by_media_uuid() {
        let task = build_uuid_task(
            "task-1",
            SourceUuidType::Disk,
            "missing-disk",
            "/",
            Some(SourceIdentitySnapshot {
                media_uuid: Some("MEDIA-1".to_string()),
                ..SourceIdentitySnapshot::default()
            }),
        );
        let mut candidate = build_volume("Card A", "/Volumes/CardA");
        candidate.disk_uuid = Some("disk-new".to_string());
        candidate.media_uuid = Some("MEDIA-1".to_string());

        let recommendation = find_task_source_recommendation(&task, &[candidate]).unwrap();
        assert!(recommendation
            .evidence
            .iter()
            .any(|item| item == "media UUID matched"));
    }

    #[test]
    fn test_source_recommendation_resolves_stale_volume_uuid_via_device_serial() {
        let task = build_uuid_task(
            "task-1",
            SourceUuidType::Volume,
            "old-volume",
            "/DCIM",
            Some(SourceIdentitySnapshot {
                device_serial: Some("SERIAL-1".to_string()),
                ..SourceIdentitySnapshot::default()
            }),
        );
        let mut candidate = build_volume("Card A", "/Volumes/CardA");
        candidate.volume_uuid = Some("volume-new".to_string());
        candidate.device_serial = Some("SERIAL-1".to_string());

        let recommendation = find_task_source_recommendation(&task, &[candidate]).unwrap();
        assert_eq!(recommendation.proposed_uuid, "volume-new");
        assert_eq!(recommendation.proposed_uuid_type, "volume");
    }

    #[test]
    fn test_source_recommendation_preserves_parsed_sub_path_when_field_missing() {
        let mut task = build_uuid_task(
            "task-1",
            SourceUuidType::Disk,
            "missing-disk",
            "/DCIM",
            Some(SourceIdentitySnapshot {
                device_serial: Some("SERIAL-1".to_string()),
                ..SourceIdentitySnapshot::default()
            }),
        );
        task.source_sub_path = None;
        let mut candidate = build_volume("Card A", "/Volumes/CardA");
        candidate.disk_uuid = Some("disk-new".to_string());
        candidate.device_serial = Some("SERIAL-1".to_string());

        let recommendation = find_task_source_recommendation(&task, &[candidate]).unwrap();
        assert_eq!(recommendation.suggested_source, "[DISK_UUID:disk-new]/DCIM");
    }

    #[test]
    fn test_source_recommendation_does_not_match_transport_serial_alone() {
        let task = build_uuid_task(
            "task-1",
            SourceUuidType::Disk,
            "missing-disk",
            "/",
            Some(SourceIdentitySnapshot {
                transport_serial: Some("USB-BRIDGE".to_string()),
                ..SourceIdentitySnapshot::default()
            }),
        );
        let mut candidate = build_volume("Card A", "/Volumes/CardA");
        candidate.disk_uuid = Some("disk-new".to_string());
        candidate.transport_serial = Some("USB-BRIDGE".to_string());

        assert!(find_task_source_recommendation(&task, &[candidate]).is_none());
    }

    #[test]
    fn test_source_recommendation_continues_past_ambiguous_device_serial() {
        let task = build_uuid_task(
            "task-1",
            SourceUuidType::Disk,
            "missing-disk",
            "/",
            Some(SourceIdentitySnapshot {
                device_serial: Some("SERIAL-1".to_string()),
                media_uuid: Some("MEDIA-UNIQUE".to_string()),
                ..SourceIdentitySnapshot::default()
            }),
        );
        let mut first = build_volume("Card A", "/Volumes/CardA");
        first.disk_uuid = Some("disk-a".to_string());
        first.device_serial = Some("SERIAL-1".to_string());
        first.media_uuid = Some("MEDIA-UNIQUE".to_string());

        let mut second = build_volume("Card B", "/Volumes/CardB");
        second.disk_uuid = Some("disk-b".to_string());
        second.device_serial = Some("SERIAL-1".to_string());
        second.media_uuid = Some("MEDIA-OTHER".to_string());

        let recommendation = find_task_source_recommendation(&task, &[first, second]).unwrap();
        assert_eq!(recommendation.proposed_uuid, "disk-a");
        assert!(recommendation
            .evidence
            .iter()
            .any(|item| item == "media UUID matched"));
    }

    #[test]
    fn test_source_recommendation_uses_unique_composite_fallback() {
        let task = build_uuid_task(
            "task-1",
            SourceUuidType::Disk,
            "missing-disk",
            "/DCIM",
            Some(SourceIdentitySnapshot {
                total_bytes: Some(512),
                filesystem_name: Some("ExFAT".to_string()),
                volume_name: Some("Untitled".to_string()),
                transport_serial: Some("USB-BRIDGE".to_string()),
                ..SourceIdentitySnapshot::default()
            }),
        );
        let mut candidate = build_volume("Untitled", "/Volumes/Untitled");
        candidate.total_bytes = Some(512);
        candidate.filesystem_name = Some("ExFAT".to_string());
        candidate.transport_serial = Some("USB-BRIDGE".to_string());
        candidate.disk_uuid = Some("disk-new".to_string());

        let recommendation = find_task_source_recommendation(&task, &[candidate]).unwrap();
        assert_eq!(recommendation.confidence_label, "medium");
        assert!(recommendation
            .evidence
            .iter()
            .any(|item| item == "capacity matched (512 bytes)"));
        assert!(recommendation
            .evidence
            .iter()
            .any(|item| item == "transport serial matched"));
    }

    fn build_camera_card(
        name: &str,
        layout: &[&str],
        body_serial: Option<&str>,
    ) -> (tempfile::TempDir, VolumeInfo) {
        let temp = tempfile::tempdir().unwrap();
        for dir in layout {
            std::fs::create_dir_all(temp.path().join(dir)).unwrap();
        }
        if let Some(serial) = body_serial {
            let folder = temp.path().join("DCIM/100MSDCF");
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(
                folder.join("DSC00001.ARW"),
                crate::camera_identity::test_support::build_tiff_with_body_serial(serial, true),
            )
            .unwrap();
        }
        let mut volume = build_volume(name, temp.path().to_str().unwrap());
        volume.total_bytes = Some(512);
        volume.filesystem_name = Some("ExFAT".to_string());
        volume.volume_uuid = Some(format!("volume-{name}"));
        (temp, volume)
    }

    fn camera_task_identity(
        body_serial: Option<&str>,
        folder_signature: Option<&str>,
    ) -> SourceIdentitySnapshot {
        SourceIdentitySnapshot {
            total_bytes: Some(512),
            filesystem_name: Some("ExFAT".to_string()),
            volume_name: Some("A7RC".to_string()),
            camera_body_serial: body_serial.map(ToString::to_string),
            camera_folder_signature: folder_signature.map(ToString::to_string),
            ..SourceIdentitySnapshot::default()
        }
    }

    const SONY_LAYOUT: [&str; 3] = ["PRIVATE/SONY", "PRIVATE/DATABASE", "PRIVATE/M4ROOT"];
    const SONY_USED_SIGNATURE: &str = "DCIM/###MSDCF|PRIVATE/DATABASE|PRIVATE/M4ROOT|PRIVATE/SONY";

    #[test]
    fn test_source_recommendation_uses_camera_body_serial_for_renamed_root_source() {
        let task = build_uuid_task(
            "task-1",
            SourceUuidType::Volume,
            "volume-before-format",
            "/",
            Some(camera_task_identity(Some("03407347"), None)),
        );
        let (_card, volume) = build_camera_card("Untitled", &[], Some("03407347"));

        let recommendation = find_task_source_recommendation(&task, &[volume]).unwrap();
        assert_eq!(recommendation.proposed_uuid, "volume-Untitled");
        assert_eq!(recommendation.confidence_label, "medium");
        assert!(recommendation
            .evidence
            .iter()
            .any(|item| item == "camera body serial matched (03407347)"));
        assert!(recommendation
            .evidence_details
            .iter()
            .any(|detail| detail.code == "cameraBodySerial"
                && detail.value.as_deref() == Some("03407347")));
    }

    #[test]
    fn test_source_recommendation_uses_folder_signature_with_low_confidence() {
        let task = build_uuid_task(
            "task-1",
            SourceUuidType::Volume,
            "volume-before-format",
            "/",
            Some(camera_task_identity(None, Some(SONY_USED_SIGNATURE))),
        );
        // 카메라에서 막 포맷한 카드: DCIM이 아직 없다.
        let (_card, volume) = build_camera_card("Untitled", &SONY_LAYOUT, None);

        let recommendation = find_task_source_recommendation(&task, &[volume]).unwrap();
        assert_eq!(recommendation.confidence_label, "low");
        assert!(recommendation
            .evidence_details
            .iter()
            .any(|detail| detail.code == "cameraFolderStructure"));
    }

    #[test]
    fn test_source_recommendation_rejects_camera_evidence_mismatch() {
        let task = build_uuid_task(
            "task-1",
            SourceUuidType::Volume,
            "volume-before-format",
            "/",
            Some(camera_task_identity(
                Some("03407347"),
                Some(SONY_USED_SIGNATURE),
            )),
        );
        let (_card, volume) = build_camera_card("Untitled", &["PRIVATE/AVCHD"], Some("99999999"));

        assert!(find_task_source_recommendation(&task, &[volume]).is_none());
    }

    #[test]
    fn test_source_recommendation_skips_identical_camera_cards() {
        let task = build_uuid_task(
            "task-1",
            SourceUuidType::Volume,
            "volume-before-format",
            "/",
            Some(camera_task_identity(Some("03407347"), None)),
        );
        let (_first_card, first) = build_camera_card("Untitled", &[], Some("03407347"));
        let (_second_card, second) = build_camera_card("Untitled 1", &[], Some("03407347"));

        assert!(find_task_source_recommendation(&task, &[first, second]).is_none());
    }

    #[test]
    fn test_refresh_identity_keeps_last_seen_camera_body_serial_for_blank_card() {
        let mut task = build_uuid_task(
            "task-1",
            SourceUuidType::Volume,
            "volume-Untitled",
            "/",
            Some(camera_task_identity(
                Some("03407347"),
                Some(SONY_USED_SIGNATURE),
            )),
        );
        let (_card, volume) = build_camera_card("Untitled", &SONY_LAYOUT, None);

        refresh_uuid_source_identity(&mut task, &[volume]);
        let identity = task.source_identity.unwrap();
        assert_eq!(identity.camera_body_serial.as_deref(), Some("03407347"));
        assert_eq!(
            identity.camera_folder_signature.as_deref(),
            Some("PRIVATE/DATABASE|PRIVATE/M4ROOT|PRIVATE/SONY")
        );
    }

    #[test]
    fn test_source_recommendation_skips_ambiguous_composite_matches() {
        let task = build_uuid_task(
            "task-1",
            SourceUuidType::Disk,
            "missing-disk",
            "/",
            Some(SourceIdentitySnapshot {
                total_bytes: Some(512),
                filesystem_name: Some("ExFAT".to_string()),
                volume_name: Some("Untitled".to_string()),
                ..SourceIdentitySnapshot::default()
            }),
        );
        let mut first = build_volume("Untitled", "/Volumes/CardA");
        first.total_bytes = Some(512);
        first.filesystem_name = Some("ExFAT".to_string());
        first.disk_uuid = Some("disk-a".to_string());

        let mut second = build_volume("Untitled", "/Volumes/CardB");
        second.total_bytes = Some(512);
        second.filesystem_name = Some("ExFAT".to_string());
        second.disk_uuid = Some("disk-b".to_string());

        assert!(find_task_source_recommendation(&task, &[first, second]).is_none());
    }

    #[test]
    fn test_accepting_recommendation_rewrites_uuid_fields_and_refreshes_identity() {
        let original_task = build_uuid_task(
            "task-1",
            SourceUuidType::Disk,
            "old-disk",
            "/DCIM",
            Some(SourceIdentitySnapshot {
                device_serial: Some("SERIAL-OLD".to_string()),
                ..SourceIdentitySnapshot::default()
            }),
        );
        let update = UpdateSyncTaskRequest {
            task_id: original_task.id.clone(),
            source: Some("[VOLUME_UUID:new-volume]/DCIM".to_string()),
            source_uuid: Some("new-volume".to_string()),
            source_uuid_type: Some(SourceUuidType::Volume),
            source_sub_path: Some("/DCIM".to_string()),
            ..UpdateSyncTaskRequest::default()
        };
        let mut updated_task = apply_sync_task_update(original_task, &update).unwrap();

        let mut volume = build_volume("Card A", "/Volumes/CardA");
        volume.volume_uuid = Some("new-volume".to_string());
        volume.disk_uuid = Some("disk-current".to_string());
        volume.device_serial = Some("SERIAL-NEW".to_string());
        volume.filesystem_name = Some("ExFAT".to_string());
        volume.total_bytes = Some(1024);

        refresh_uuid_source_identity(&mut updated_task, &[volume]);

        assert_eq!(updated_task.source_uuid.as_deref(), Some("new-volume"));
        assert_eq!(updated_task.source_uuid_type, Some(SourceUuidType::Volume));
        let identity = updated_task.source_identity.unwrap();
        assert_eq!(
            identity.last_seen_volume_uuid.as_deref(),
            Some("new-volume")
        );
        assert_eq!(
            identity.last_seen_disk_uuid.as_deref(),
            Some("disk-current")
        );
        assert_eq!(identity.device_serial.as_deref(), Some("SERIAL-NEW"));
    }

    #[test]
    fn test_retargeting_uuid_source_clears_stale_identity_when_new_media_missing() {
        let original_task = build_uuid_task(
            "task-1",
            SourceUuidType::Disk,
            "old-disk",
            "/DCIM",
            Some(SourceIdentitySnapshot {
                device_serial: Some("SERIAL-OLD".to_string()),
                last_seen_disk_uuid: Some("old-disk".to_string()),
                ..SourceIdentitySnapshot::default()
            }),
        );
        let update = UpdateSyncTaskRequest {
            task_id: original_task.id.clone(),
            source: Some("[VOLUME_UUID:new-volume]/DCIM".to_string()),
            source_uuid: Some("new-volume".to_string()),
            source_uuid_type: Some(SourceUuidType::Volume),
            source_sub_path: Some("/DCIM".to_string()),
            ..UpdateSyncTaskRequest::default()
        };
        let mut updated_task = apply_sync_task_update(original_task, &update).unwrap();

        assert!(updated_task.source_identity.is_none());

        refresh_uuid_source_identity(&mut updated_task, &[]);
        assert!(updated_task.source_identity.is_none());
    }

    #[test]
    fn test_non_source_updates_preserve_existing_uuid_identity() {
        let original_task = build_uuid_task(
            "task-1",
            SourceUuidType::Disk,
            "old-disk",
            "/DCIM",
            Some(SourceIdentitySnapshot {
                device_serial: Some("SERIAL-OLD".to_string()),
                last_seen_disk_uuid: Some("old-disk".to_string()),
                ..SourceIdentitySnapshot::default()
            }),
        );
        let update = UpdateSyncTaskRequest {
            task_id: original_task.id.clone(),
            name: Some("Renamed task".to_string()),
            ..UpdateSyncTaskRequest::default()
        };
        let mut updated_task = apply_sync_task_update(original_task, &update).unwrap();

        refresh_uuid_source_identity(&mut updated_task, &[]);

        let identity = updated_task.source_identity.unwrap();
        assert_eq!(identity.device_serial.as_deref(), Some("SERIAL-OLD"));
        assert_eq!(identity.last_seen_disk_uuid.as_deref(), Some("old-disk"));
    }

    #[test]
    fn test_normalize_uuid_sub_path_normalizes_common_cases() {
        assert_eq!(normalize_uuid_sub_path("").unwrap(), "/");
        assert_eq!(normalize_uuid_sub_path("DCIM").unwrap(), "/DCIM");
        assert_eq!(
            normalize_uuid_sub_path("//DCIM//100MSDCF//").unwrap(),
            "/DCIM/100MSDCF"
        );
    }

    #[test]
    fn test_normalize_uuid_sub_path_rejects_parent_traversal() {
        let result = normalize_uuid_sub_path("/DCIM/../secret");
        assert!(result.is_err());
        assert!(result
            .err()
            .unwrap_or_default()
            .contains("escapes the mounted volume root"));
    }

    #[test]
    fn test_validate_runtime_tasks_rejects_malformed_uuid_token() {
        let tasks = vec![build_runtime_task_with_paths(
            "invalid",
            "[VOLUME_UUID:broken-token",
            "/dst/invalid",
            false,
        )];

        let result = validate_runtime_tasks(&tasks);
        assert!(result.is_err());
        assert!(result
            .err()
            .unwrap_or_default()
            .contains("Invalid UUID source token format"));
    }

    #[test]
    fn test_validate_runtime_tasks_rejects_uuid_subpath_escape() {
        let tasks = vec![build_runtime_task_with_paths(
            "escape",
            "[VOLUME_UUID:uuid-a]/../../outside",
            "/dst/escape",
            false,
        )];

        let result = validate_runtime_tasks(&tasks);
        assert!(result.is_err());
        assert!(result
            .err()
            .unwrap_or_default()
            .contains("escapes the mounted volume root"));
    }

    #[test]
    fn test_validate_runtime_tasks_normalizes_unmounted_uuid_tokens_before_overlap_check() {
        let test_uuid = "NOT_A_REAL_UUID_FOR_TEST_ONLY";
        let source = format!("[DISK_UUID:{test_uuid}]DCIM");
        let target = format!("[DISK_UUID:{test_uuid}]/DCIM");
        let tasks = vec![build_runtime_task_with_paths(
            "normalize",
            &source,
            &target,
            false,
        )];

        let result = validate_runtime_tasks(&tasks);
        assert!(result.is_err());
        assert!(result
            .err()
            .unwrap_or_default()
            .contains("overlapping source/target paths"));
    }

    #[test]
    fn test_ensure_non_overlapping_paths_rejects_nested_target() {
        let result = ensure_non_overlapping_paths(
            Path::new("/Volumes/CARD"),
            Path::new("/Volumes/CARD/DCIM"),
        );

        assert!(result.is_err());
        assert!(result.err().unwrap_or_default().contains("overlap"));
    }

    #[test]
    fn test_classify_missing_target_path_allows_missing_subdir_on_mounted_volume() {
        let mounted = HashSet::from(["/volumes/evo990".to_string()]);

        let result = classify_missing_target_path(Path::new("/Volumes/EVO990/repo"), &mounted)
            .expect("mounted volume root should allow creating subdir");

        assert_eq!(result, TargetPreflightKind::WillCreateDirectory);
    }

    #[test]
    fn test_classify_missing_target_path_rejects_unmounted_volume_target() {
        let mounted = HashSet::from(["/volumes/evo990".to_string()]);

        let result = classify_missing_target_path(Path::new("/Volumes/kimjeongjin/repo"), &mounted);

        assert!(result.is_err());
        assert!(result
            .err()
            .unwrap_or_default()
            .contains("Target volume is not mounted"));
    }

    #[test]
    fn test_classify_missing_target_path_is_case_insensitive_for_volumes_prefix() {
        let mounted = HashSet::from(["/volumes/evo990".to_string()]);

        let result = classify_missing_target_path(Path::new("/volumes/EVO990/repo"), &mounted)
            .expect("lowercase /volumes prefix should still be recognized");

        assert_eq!(result, TargetPreflightKind::WillCreateDirectory);
    }

    #[test]
    fn test_classify_missing_target_path_allows_missing_general_directory() {
        let mounted = HashSet::from(["/volumes/evo990".to_string()]);

        let result =
            classify_missing_target_path(Path::new("/Users/test/new-backup-dir"), &mounted)
                .expect("general missing directory should be creatable");

        assert_eq!(result, TargetPreflightKind::WillCreateDirectory);
    }

    #[tokio::test]
    async fn test_preflight_target_path_creates_missing_directory_for_sync() {
        let base = tempdir().expect("tempdir should be created");
        let target = base.path().join("nested/backup");

        let result = preflight_target_path(&target, true)
            .await
            .expect("sync preflight should create missing directory");

        assert_eq!(result.kind, TargetPreflightKind::CreatedDirectory);
        assert!(target.is_dir());
    }

    #[tokio::test]
    async fn test_preflight_target_path_reports_ready_missing_and_non_directory_targets() {
        let base = tempdir().expect("tempdir should be created");

        let ready = preflight_target_path(base.path(), false)
            .await
            .expect("existing directory is ready");
        assert_eq!(ready.kind, TargetPreflightKind::Ready);
        assert_eq!(ready.path, base.path().display().to_string());

        // Dry Run은 없는 타깃을 만들지 않고 "만들 예정"으로만 알린다.
        let missing = base.path().join("not/yet");
        let planned = preflight_target_path(&missing, false)
            .await
            .expect("dry-run preflight should allow a missing directory");
        assert_eq!(planned.kind, TargetPreflightKind::WillCreateDirectory);
        assert!(!missing.exists());
        assert!(!base.path().join("not").exists());

        let file = base.path().join("backup.txt");
        std::fs::write(&file, b"file").expect("file should be written");
        for create_missing in [false, true] {
            let error = preflight_target_path(&file, create_missing)
                .await
                .expect_err("a file cannot be a sync target");
            assert!(error.contains("Target path exists but is not a directory"));
        }
        // 타깃 경로 중간에 파일이 있으면 폴더를 만들 수 없다.
        let error = preflight_target_path(&file.join("child"), true)
            .await
            .expect_err("cannot create a directory below a file");
        assert!(
            error.contains("Failed to access target path")
                || error.contains("Failed to create target directory"),
            "unexpected error: {error}"
        );
        assert_eq!(std::fs::read(&file).expect("file should remain"), b"file");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_preflight_target_path_reports_permission_errors() {
        use std::os::unix::fs::PermissionsExt;

        // 단언이 실패하거나 패닉이 나도 임시 폴더를 지울 수 있게 권한을 되돌린다.
        struct RestorePermissions(std::path::PathBuf);
        impl Drop for RestorePermissions {
            fn drop(&mut self) {
                let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
            }
        }

        let base = tempdir().expect("tempdir should be created");
        let locked = base.path().join("locked");
        std::fs::create_dir(&locked).expect("dir should be created");
        let _restore = RestorePermissions(locked.clone());

        // 쓰기 금지 폴더 아래에는 타깃을 만들 수 없다.
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555))
            .expect("permissions should change");
        let create_result = preflight_target_path(&locked.join("backup"), true).await;
        // 검색 권한도 없으면 타깃이 있는지조차 확인할 수 없다.
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000))
            .expect("permissions should change");
        let access_result = preflight_target_path(&locked.join("backup"), true).await;
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755))
            .expect("permissions should be restored");

        let create_error = create_result.expect_err("creation should be denied");
        assert!(create_error.contains("Failed to create target directory"));
        assert!(create_error.contains("Permission denied"));
        let access_error = access_result.expect_err("access should be denied");
        assert!(access_error.contains("Failed to access target path"));
        assert!(access_error.contains("Permission denied"));
        assert!(!locked.join("backup").exists());
    }

    #[tokio::test]
    async fn test_sync_dry_run_internal_cleans_up_cancel_token_on_error() {
        let state = build_app_state();
        let base = tempdir().expect("tempdir should be created");
        let target = base.path().join("target");
        std::fs::create_dir_all(&target).expect("target directory should be created");

        let result = sync_dry_run_internal(DryRunRequest {
            app: None,
            diff_batch_channel: None,
            task_id: "task-1".to_string(),
            source: base.path().join("missing-source"),
            target,
            checksum_mode: false,
            exclude_patterns: Vec::new(),
            save_rule: None,
            state: &state,
            external_cancel_token: None,
            mcp_job_id: None,
        })
        .await;

        assert!(result.is_err());
        assert!(state.dry_run_cancel_tokens.read().await.is_empty());
    }

    #[tokio::test]
    async fn test_runtime_get_state_includes_dry_running_tasks() {
        let state = build_app_state();

        {
            let mut running = state.dry_running_tasks.write().await;
            running.insert("task-1".to_string());
        }

        let runtime = runtime_get_state_internal(&state).await;

        assert_eq!(runtime.dry_running_tasks, vec!["task-1".to_string()]);
    }

    #[test]
    fn test_dry_run_live_state_throttles_progress_and_flushes_timed_batches() {
        let live = DryRunLiveState::new();
        let base = Instant::now();
        let scan_progress = build_dry_run_progress(
            DryRunPhase::ScanningSource,
            "scanning",
            1,
            0,
            DryRunSummary {
                total_files: 1,
                files_to_copy: 0,
                files_modified: 0,
                bytes_to_copy: 0,
            },
        );

        let (first_progress, first_batch) = live.record_progress(scan_progress.clone(), base);
        assert_eq!(
            first_progress
                .as_ref()
                .map(|progress| progress.message.as_str()),
            Some("scanning")
        );
        assert!(first_batch.is_none());

        let (second_progress, second_batch) =
            live.record_progress(scan_progress.clone(), base + Duration::from_millis(50));
        assert!(second_progress.is_none());
        assert!(second_batch.is_none());

        let compare_progress = build_dry_run_progress(
            DryRunPhase::Comparing,
            "compare",
            2,
            3,
            DryRunSummary {
                total_files: 3,
                files_to_copy: 2,
                files_modified: 1,
                bytes_to_copy: 4096,
            },
        );
        let diff_a = FileDiff {
            path: PathBuf::from("b.txt"),
            kind: FileDiffKind::New,
            source_size: Some(1024),
            target_size: None,
            checksum_source: None,
            checksum_target: None,
            target_path: None,
            source_root: None,
        };
        let diff_b = FileDiff {
            path: PathBuf::from("a.txt"),
            kind: FileDiffKind::Modified,
            source_size: Some(2048),
            target_size: Some(1024),
            checksum_source: None,
            checksum_target: None,
            target_path: None,
            source_root: None,
        };

        assert!(live
            .record_diff(
                diff_a,
                compare_progress.clone(),
                base + Duration::from_millis(120)
            )
            .is_none());
        assert!(live
            .record_diff(
                diff_b,
                compare_progress.clone(),
                base + Duration::from_millis(180)
            )
            .is_none());

        let (third_progress, timed_batch) =
            live.record_progress(compare_progress.clone(), base + Duration::from_millis(320));
        assert!(third_progress.is_some());
        let (diffs, batch_progress) = timed_batch.expect("timed batch should flush");
        assert_eq!(diffs.len(), 2);
        assert_eq!(batch_progress.phase, DryRunPhase::Comparing);
        assert_eq!(batch_progress.message, "compare");
    }

    #[test]
    fn test_dry_run_live_state_flushes_on_batch_size_limit() {
        let live = DryRunLiveState::new();
        let progress = build_dry_run_progress(
            DryRunPhase::Comparing,
            "compare",
            50,
            50,
            DryRunSummary {
                total_files: 50,
                files_to_copy: 50,
                files_modified: 0,
                bytes_to_copy: 1024,
            },
        );

        let mut batch = None;
        for index in 0..50 {
            let diff = FileDiff {
                path: PathBuf::from(format!("file-{index}.txt")),
                kind: FileDiffKind::New,
                source_size: Some(1),
                target_size: None,
                checksum_source: None,
                checksum_target: None,
                target_path: None,
                source_root: None,
            };
            batch = live.record_diff(diff, progress.clone(), Instant::now());
        }

        let (diffs, batch_progress) = batch.expect("batch size flush should trigger");
        assert_eq!(diffs.len(), 50);
        assert_eq!(batch_progress.phase, DryRunPhase::Comparing);
    }

    #[test]
    fn test_sync_live_state_flushes_timed_batches() {
        let live = SyncLiveState::new();
        let base = Instant::now();

        assert!(live
            .record_entry(
                SyncFileEntry {
                    path: PathBuf::from("a.txt"),
                    kind: FileDiffKind::New,
                    status: SyncFileStatus::Copied,
                    source_size: Some(1),
                    target_size: Some(0),
                    error: None,
                    target_path: None,
                    source_root: None,
                },
                base,
            )
            .is_none());

        let batch = live.record_entry(
            SyncFileEntry {
                path: PathBuf::from("b.txt"),
                kind: FileDiffKind::Modified,
                status: SyncFileStatus::Failed,
                source_size: Some(2),
                target_size: Some(1),
                error: Some("copy failed".to_string()),
                target_path: None,
                source_root: None,
            },
            base + Duration::from_millis(250),
        );

        let entries = batch.expect("timed batch should flush");
        assert_eq!(entries.len(), 2);
    }

    #[test]
    fn test_sync_live_state_flushes_on_batch_size_limit() {
        let live = SyncLiveState::new();

        let mut batch = None;
        for index in 0..50 {
            batch = live.record_entry(
                SyncFileEntry {
                    path: PathBuf::from(format!("file-{index}.txt")),
                    kind: FileDiffKind::New,
                    status: SyncFileStatus::Copied,
                    source_size: Some(1),
                    target_size: Some(0),
                    error: None,
                    target_path: None,
                    source_root: None,
                },
                Instant::now(),
            );
        }

        let entries = batch.expect("batch size flush should trigger");
        assert_eq!(entries.len(), 50);
    }

    #[test]
    fn test_sync_live_state_flushes_pending_entries_explicitly() {
        let live = SyncLiveState::new();
        assert!(live
            .record_entry(
                SyncFileEntry {
                    path: PathBuf::from("tail.txt"),
                    kind: FileDiffKind::New,
                    status: SyncFileStatus::Copied,
                    source_size: Some(1),
                    target_size: Some(0),
                    error: None,
                    target_path: None,
                    source_root: None,
                },
                Instant::now(),
            )
            .is_none());

        let entries = live
            .flush_pending_entries()
            .expect("explicit flush should return pending entries");
        assert_eq!(entries.len(), 1);
    }

    #[tokio::test]
    async fn test_sync_dry_run_internal_returns_sorted_diff_order() {
        let state = build_app_state();
        let base = tempdir().expect("tempdir should be created");
        let source = base.path().join("source");
        let target = base.path().join("target");
        std::fs::create_dir_all(&source).expect("source directory should be created");
        std::fs::create_dir_all(&target).expect("target directory should be created");

        std::fs::write(source.join("b.txt"), b"bbb").expect("should write b.txt");
        std::fs::write(source.join("a.txt"), b"aaa").expect("should write a.txt");

        let result = sync_dry_run_internal(DryRunRequest {
            app: None,
            diff_batch_channel: None,
            task_id: "task-1".to_string(),
            source: source.clone(),
            target: target.clone(),
            checksum_mode: false,
            exclude_patterns: Vec::new(),
            save_rule: None,
            state: &state,
            external_cancel_token: None,
            mcp_job_id: None,
        })
        .await
        .expect("dry run should succeed");

        let paths: Vec<String> = result
            .diffs
            .iter()
            .map(|diff| diff.path.to_string_lossy().to_string())
            .collect();

        assert_eq!(paths, vec!["a.txt".to_string(), "b.txt".to_string()]);
    }

    #[tokio::test]
    async fn test_sync_dry_run_internal_stores_and_replaces_reusable_artifact() {
        let state = build_app_state();
        let base = tempdir().expect("tempdir should be created");
        let source = base.path().join("source");
        let target = base.path().join("target");
        std::fs::create_dir_all(&source).expect("source directory should be created");
        std::fs::create_dir_all(&target).expect("target directory should be created");

        std::fs::write(source.join("a.txt"), b"aaa").expect("should write a.txt");
        sync_dry_run_internal(DryRunRequest {
            app: None,
            diff_batch_channel: None,
            task_id: "task-1".to_string(),
            source: source.clone(),
            target: target.clone(),
            checksum_mode: false,
            exclude_patterns: Vec::new(),
            save_rule: None,
            state: &state,
            external_cancel_token: None,
            mcp_job_id: None,
        })
        .await
        .expect("first dry run should succeed");

        let first_paths: Vec<String> = {
            let artifacts = state.dry_run_artifacts.read().await;
            let artifact = artifacts
                .get("task-1")
                .expect("first dry run should store an artifact");
            artifact
                .result
                .diffs
                .iter()
                .map(|diff| diff.path.to_string_lossy().to_string())
                .collect()
        };
        assert_eq!(first_paths, vec!["a.txt".to_string()]);

        std::fs::remove_file(source.join("a.txt")).expect("should remove a.txt");
        std::fs::write(source.join("b.txt"), b"bbb").expect("should write b.txt");

        sync_dry_run_internal(DryRunRequest {
            app: None,
            diff_batch_channel: None,
            task_id: "task-1".to_string(),
            source: source.clone(),
            target: target.clone(),
            checksum_mode: false,
            exclude_patterns: Vec::new(),
            save_rule: None,
            state: &state,
            external_cancel_token: None,
            mcp_job_id: None,
        })
        .await
        .expect("second dry run should succeed");

        let second_paths: Vec<String> = {
            let artifacts = state.dry_run_artifacts.read().await;
            let artifact = artifacts
                .get("task-1")
                .expect("second dry run should replace the artifact");
            artifact
                .result
                .diffs
                .iter()
                .map(|diff| diff.path.to_string_lossy().to_string())
                .collect()
        };
        assert_eq!(second_paths, vec!["b.txt".to_string()]);
    }

    #[tokio::test]
    async fn test_dry_run_artifact_with_save_rule_tracks_mapped_target_and_template_changes() {
        let state = build_app_state();
        let base = tempdir().expect("tempdir should be created");
        let source = base.path().join("source");
        let target = base.path().join("target");
        std::fs::create_dir_all(source.join("DCIM/100MSDCF")).expect("source dirs");
        std::fs::create_dir_all(&target).expect("target directory should be created");
        std::fs::write(source.join("DCIM/100MSDCF/DSC00001.JPG"), b"jpg").expect("write jpg");

        let templates = state
            .config_store
            .load_save_rule_templates()
            .expect("built-in templates");
        let by_type = templates
            .iter()
            .find(|template| template.id == save_rules::PRESET_CAMERA_BY_TYPE)
            .cloned()
            .expect("by-type preset");

        let result = sync_dry_run_internal(DryRunRequest {
            app: None,
            diff_batch_channel: None,
            task_id: "task-1".to_string(),
            source: source.clone(),
            target: target.clone(),
            checksum_mode: false,
            exclude_patterns: Vec::new(),
            save_rule: Some(by_type.clone()),
            state: &state,
            external_cancel_token: None,
            mcp_job_id: None,
        })
        .await
        .expect("dry run should succeed");
        assert_eq!(result.diffs.len(), 1);
        assert_eq!(
            result.diffs[0].target_path.as_deref(),
            Some(Path::new("Photo/DSC00001.JPG"))
        );

        let artifact = load_dry_run_artifact("task-1", &state)
            .await
            .expect("artifact should be stored");
        assert_eq!(artifact.config.save_rule.as_ref(), Some(&by_type));
        assert_eq!(
            artifact.candidates[0].target_relative_path.as_deref(),
            Some(Path::new("Photo/DSC00001.JPG"))
        );

        let source_raw = source.to_string_lossy().to_string();
        let target_raw = target.to_string_lossy().to_string();
        validate_dry_run_artifact(
            &artifact,
            DryRunArtifactContext {
                raw_source: &source_raw,
                raw_target: &target_raw,
                source: &source,
                extra_sources: &[],
                target: &target,
                checksum_mode: false,
                exclude_patterns: &[],
                save_rule: Some(&by_type),
            },
            None,
        )
        .await
        .expect("unchanged template should validate");

        // 템플릿이 바뀌면 캐시된 dry run은 더 이상 유효하지 않다.
        let mut edited = by_type.clone();
        edited.category_names.image = "Pictures".to_string();
        let error = validate_dry_run_artifact(
            &artifact,
            DryRunArtifactContext {
                raw_source: &source_raw,
                raw_target: &target_raw,
                source: &source,
                extra_sources: &[],
                target: &target,
                checksum_mode: false,
                exclude_patterns: &[],
                save_rule: Some(&edited),
            },
            None,
        )
        .await
        .expect_err("edited template should invalidate the artifact");
        assert!(error.contains(DRY_RUN_ARTIFACT_STALE_ERROR));

        // 매핑된 타깃 경로에 파일이 생기면 후보 스냅샷이 달라져 무효화된다.
        std::fs::create_dir_all(target.join("Photo")).expect("target photo dir");
        std::fs::write(target.join("Photo/DSC00001.JPG"), b"jpg").expect("write target jpg");
        let error = validate_dry_run_artifact(
            &artifact,
            DryRunArtifactContext {
                raw_source: &source_raw,
                raw_target: &target_raw,
                source: &source,
                extra_sources: &[],
                target: &target,
                checksum_mode: false,
                exclude_patterns: &[],
                save_rule: Some(&by_type),
            },
            None,
        )
        .await
        .expect_err("changed mapped target should invalidate the artifact");
        assert!(error.contains(DRY_RUN_ARTIFACT_STALE_ERROR), "{error}");
    }

    #[tokio::test]
    async fn test_create_sync_task_rejects_unknown_save_rule_id() {
        let state = build_app_state();
        let base = tempdir().expect("tempdir should be created");
        let source = base.path().join("source");
        let target = base.path().join("target");
        std::fs::create_dir_all(&source).expect("source");
        std::fs::create_dir_all(&target).expect("target");
        let build = |save_rule_id: Option<&str>| SyncTaskRecord {
            id: "task-rule".to_string(),
            name: "Task".to_string(),
            source: source.to_string_lossy().to_string(),
            source_bookmark: None,
            source_network_mount: None,
            target: target.to_string_lossy().to_string(),
            target_bookmark: None,
            target_network_mount: None,
            checksum_mode: false,
            verify_after_copy: true,
            exclusion_sets: Vec::new(),
            watch_mode: false,
            auto_unmount: false,
            source_type: Some(SourceType::Path),
            source_uuid: None,
            source_uuid_type: None,
            source_sub_path: None,
            source_identity: None,
            recurring_schedules: Vec::new(),
            save_rule_id: save_rule_id.map(str::to_string),
            extra_sources: Default::default(),
            skip_previously_copied: false,
        };

        let error =
            create_sync_task_internal(build(Some("no-such-template")), None, None, None, &state)
                .await
                .expect_err("unknown template must be rejected");
        assert!(error.contains("Save rule template not found"), "{error}");

        let created = create_sync_task_internal(
            build(Some(save_rules::PRESET_CAMERA_BY_TYPE)),
            None,
            None,
            None,
            &state,
        )
        .await
        .expect("known template is accepted");
        assert_eq!(
            created.save_rule_id.as_deref(),
            Some(save_rules::PRESET_CAMERA_BY_TYPE)
        );
    }

    #[tokio::test]
    async fn test_find_orphan_files_internal_honors_save_rule_mapping() {
        let state = build_app_state();
        let base = tempdir().expect("tempdir should be created");
        let source = base.path().join("source");
        let target = base.path().join("target");
        std::fs::create_dir_all(source.join("DCIM/100MSDCF")).expect("source dirs");
        std::fs::create_dir_all(target.join("Photo")).expect("target dirs");
        std::fs::write(source.join("DCIM/100MSDCF/DSC00001.JPG"), b"jpg").expect("write jpg");
        std::fs::write(target.join("Photo/DSC00001.JPG"), b"jpg").expect("write target jpg");
        std::fs::write(target.join("Photo/DSC00002.JPG"), b"old").expect("write stale jpg");

        state
            .config_store
            .save_tasks(&[SyncTaskRecord {
                id: "task-1".to_string(),
                name: "Task".to_string(),
                source: source.to_string_lossy().to_string(),
                source_bookmark: None,
                source_network_mount: None,
                target: target.to_string_lossy().to_string(),
                target_bookmark: None,
                target_network_mount: None,
                checksum_mode: false,
                verify_after_copy: true,
                exclusion_sets: Vec::new(),
                watch_mode: false,
                auto_unmount: false,
                source_type: Some(SourceType::Path),
                source_uuid: None,
                source_uuid_type: None,
                source_sub_path: None,
                source_identity: None,
                recurring_schedules: Vec::new(),
                save_rule_id: Some(save_rules::PRESET_CAMERA_BY_TYPE.to_string()),
                extra_sources: Default::default(),
                skip_previously_copied: false,
            }])
            .expect("tasks should save");

        let save_rule = resolve_save_rule_by_id(Some(save_rules::PRESET_CAMERA_BY_TYPE), &state)
            .expect("preset should resolve");
        assert!(save_rule.is_some());
        assert!(resolve_save_rule_by_id(Some("missing-template"), &state).is_err());
        assert_eq!(
            resolve_save_rule_by_id(None, &state).expect("none resolves"),
            None
        );

        let orphans = find_orphan_files_internal(
            "task-1".to_string(),
            source.clone(),
            target.clone(),
            Vec::new(),
            save_rule,
            &state,
            None,
        )
        .await
        .expect("orphan scan should succeed");
        let paths: Vec<String> = orphans
            .iter()
            .map(|orphan| orphan.path.to_string_lossy().to_string())
            .collect();
        assert_eq!(paths, vec!["Photo/DSC00002.JPG".to_string()]);
    }

    #[tokio::test]
    async fn cached_dry_run_requires_same_copy_history_state() {
        let base = tempdir().expect("tempdir should be created");
        let source = base.path().join("source");
        let target = base.path().join("target");
        std::fs::create_dir_all(&source).expect("source directory should be created");
        std::fs::create_dir_all(&target).expect("target directory should be created");
        std::fs::write(source.join("DSC00001.ARW"), b"raw").expect("should write source file");

        let engine = crate::sync_engine::SyncEngine::new(source.clone(), target.clone());
        let options = crate::sync_engine::types::SyncOptions::default();
        let (dry_run, conflicts) = engine
            .prepare_sync_plan_with_progress(&options, |_| {}, |_, _| {})
            .await
            .expect("dry run plan should succeed");
        let source_raw = source.to_string_lossy().to_string();
        let target_raw = target.to_string_lossy().to_string();
        let mut artifact = build_dry_run_artifact(
            DryRunArtifactContext {
                raw_source: &source_raw,
                raw_target: &target_raw,
                source: &source,
                extra_sources: &[],
                target: &target,
                checksum_mode: false,
                exclude_patterns: &[],
                save_rule: None,
            },
            &dry_run,
            &conflicts,
        )
        .await
        .expect("artifact should be created");

        let key = |name: &str| crate::copy_history::CopyHistoryKey {
            name: name.to_string(),
            size: 3,
            captured: "mtime:1".to_string(),
        };
        let history = crate::copy_history::CopyHistoryLedger::from_keys([key("A.ARW")]);

        ensure_dry_run_artifact_copy_history_matches(&artifact, None)
            .expect("plan without history matches a run without history");
        // Dry Run은 기록을 읽었는데, 지금은 기록을 읽을 수 없어 옵션 없이 실행되는 경우.
        artifact.copy_history_fingerprint = Some(history.fingerprint());
        let error = ensure_dry_run_artifact_copy_history_matches(&artifact, None)
            .expect_err("history state change should invalidate the cached plan");
        assert!(error.contains(DRY_RUN_ARTIFACT_STALE_ERROR));
        ensure_dry_run_artifact_copy_history_matches(&artifact, Some(&history))
            .expect("same history keeps the cached plan");

        // 기록 파일이 지워져 빈 기록이 된 경우와, 다른 동기화가 기록을 더한 경우.
        let emptied = crate::copy_history::CopyHistoryLedger::default();
        assert!(ensure_dry_run_artifact_copy_history_matches(&artifact, Some(&emptied)).is_err());
        // 같은 항목 수지만 내용이 다른 기록 (다른 디스크에서 만든 기록 등).
        let same_len = crate::copy_history::CopyHistoryLedger::from_keys([key("Z.ARW")]);
        assert_eq!(same_len.len(), history.len());
        assert!(ensure_dry_run_artifact_copy_history_matches(&artifact, Some(&same_len)).is_err());
        history.insert(key("B.ARW"));
        assert!(ensure_dry_run_artifact_copy_history_matches(&artifact, Some(&history)).is_err());
    }

    #[test]
    fn skip_basis_change_in_cached_plan_is_reported_as_stale() {
        let skipped = format!(
            "{}: /src/A.JPG; run the sync again",
            crate::sync_engine::engine::SKIPPED_FILE_CHANGED_ERROR
        );
        let target = format!(
            "{}; run the sync again",
            crate::sync_engine::engine::SKIP_TARGET_CHANGED_ERROR
        );
        assert!(
            stale_aware_copy_error(skipped.clone(), true).starts_with(DRY_RUN_ARTIFACT_STALE_ERROR)
        );
        assert!(stale_aware_copy_error(target, true).starts_with(DRY_RUN_ARTIFACT_STALE_ERROR));
        // 캐시 없이 실행했으면 다시 실행하면 새로 비교하므로 그대로 둔다.
        assert_eq!(stale_aware_copy_error(skipped.clone(), false), skipped);
        assert_eq!(
            stale_aware_copy_error("disk full".to_string(), true),
            "disk full"
        );
    }

    #[tokio::test]
    async fn test_validate_dry_run_artifact_accepts_unchanged_snapshot_and_rejects_changes() {
        let base = tempdir().expect("tempdir should be created");
        let source = base.path().join("source");
        let target = base.path().join("target");
        std::fs::create_dir_all(&source).expect("source directory should be created");
        std::fs::create_dir_all(&target).expect("target directory should be created");
        std::fs::write(source.join("clip.mov"), b"original").expect("should write source file");

        let engine = crate::sync_engine::SyncEngine::new(source.clone(), target.clone());
        let options = crate::sync_engine::types::SyncOptions::default();
        let (dry_run, conflicts) = engine
            .prepare_sync_plan_with_progress(&options, |_| {}, |_, _| {})
            .await
            .expect("dry run plan should succeed");

        let source_raw = source.to_string_lossy().to_string();
        let target_raw = target.to_string_lossy().to_string();
        let artifact = build_dry_run_artifact(
            DryRunArtifactContext {
                raw_source: &source_raw,
                raw_target: &target_raw,
                source: &source,
                extra_sources: &[],
                target: &target,
                checksum_mode: false,
                exclude_patterns: &[],
                save_rule: None,
            },
            &dry_run,
            &conflicts,
        )
        .await
        .expect("artifact should be created");

        validate_dry_run_artifact(
            &artifact,
            DryRunArtifactContext {
                raw_source: &source_raw,
                raw_target: &target_raw,
                source: &source,
                extra_sources: &[],
                target: &target,
                checksum_mode: false,
                exclude_patterns: &[],
                save_rule: None,
            },
            None,
        )
        .await
        .expect("unchanged artifact should validate");

        std::fs::write(source.join("clip.mov"), b"changed-content")
            .expect("should change source file");

        let error = validate_dry_run_artifact(
            &artifact,
            DryRunArtifactContext {
                raw_source: &source_raw,
                raw_target: &target_raw,
                source: &source,
                extra_sources: &[],
                target: &target,
                checksum_mode: false,
                exclude_patterns: &[],
                save_rule: None,
            },
            None,
        )
        .await
        .expect_err("changed candidate should invalidate the reusable dry run");

        assert!(error.contains("Dry Run result is stale"));
    }

    #[tokio::test]
    async fn test_validate_dry_run_artifact_stale_check_does_not_create_missing_target() {
        let base = tempdir().expect("tempdir should be created");
        let source = base.path().join("source");
        let missing_target = base.path().join("missing-target/nested");
        std::fs::create_dir_all(&source).expect("source directory should be created");
        std::fs::write(source.join("clip.mov"), b"original").expect("should write source file");

        let engine = crate::sync_engine::SyncEngine::new(source.clone(), missing_target.clone());
        let options = crate::sync_engine::types::SyncOptions::default();
        let (dry_run, conflicts) = engine
            .prepare_sync_plan_with_progress(&options, |_| {}, |_, _| {})
            .await
            .expect("dry run plan should succeed");
        let source_raw = source.to_string_lossy().to_string();
        let target_raw = missing_target.to_string_lossy().to_string();
        let artifact = build_dry_run_artifact(
            DryRunArtifactContext {
                raw_source: &source_raw,
                raw_target: &target_raw,
                source: &source,
                extra_sources: &[],
                target: &missing_target,
                checksum_mode: false,
                exclude_patterns: &[],
                save_rule: None,
            },
            &dry_run,
            &conflicts,
        )
        .await
        .expect("artifact should be created");

        std::fs::write(source.join("clip.mov"), b"changed-content")
            .expect("should mutate source after artifact creation");

        let error = validate_dry_run_artifact(
            &artifact,
            DryRunArtifactContext {
                raw_source: &source_raw,
                raw_target: &target_raw,
                source: &source,
                extra_sources: &[],
                target: &missing_target,
                checksum_mode: false,
                exclude_patterns: &[],
                save_rule: None,
            },
            None,
        )
        .await
        .expect_err("stale artifact should fail");

        assert!(error.contains("Dry Run result is stale"));
        assert!(
            !missing_target.exists(),
            "stale validation must not create the missing target directory"
        );
    }

    #[tokio::test]
    async fn test_validate_dry_run_artifact_honors_cancel_token() {
        let base = tempdir().expect("tempdir should be created");
        let source = base.path().join("source");
        let target = base.path().join("target");
        std::fs::create_dir_all(&source).expect("source directory should be created");
        std::fs::create_dir_all(&target).expect("target directory should be created");

        for index in 0..64 {
            std::fs::write(source.join(format!("file-{index}.txt")), b"payload")
                .expect("should write source file");
        }

        let engine = crate::sync_engine::SyncEngine::new(source.clone(), target.clone());
        let options = crate::sync_engine::types::SyncOptions::default();
        let (dry_run, conflicts) = engine
            .prepare_sync_plan_with_progress(&options, |_| {}, |_, _| {})
            .await
            .expect("dry run plan should succeed");
        let source_raw = source.to_string_lossy().to_string();
        let target_raw = target.to_string_lossy().to_string();
        let artifact = build_dry_run_artifact(
            DryRunArtifactContext {
                raw_source: &source_raw,
                raw_target: &target_raw,
                source: &source,
                extra_sources: &[],
                target: &target,
                checksum_mode: false,
                exclude_patterns: &[],
                save_rule: None,
            },
            &dry_run,
            &conflicts,
        )
        .await
        .expect("artifact should be created");

        let cancel_token = CancellationToken::new();
        cancel_token.cancel();

        let error = validate_dry_run_artifact(
            &artifact,
            DryRunArtifactContext {
                raw_source: &source_raw,
                raw_target: &target_raw,
                source: &source,
                extra_sources: &[],
                target: &target,
                checksum_mode: false,
                exclude_patterns: &[],
                save_rule: None,
            },
            Some(&cancel_token),
        )
        .await
        .expect_err("cancelled validation should stop immediately");

        assert_eq!(error, "Operation cancelled by user");
    }

    #[test]
    fn test_decide_runtime_auto_unmount_requests_confirmation_when_zero_copy() {
        let decision = decide_runtime_auto_unmount(true, false, 0);
        assert_eq!(decision, RuntimeAutoUnmountDecision::RequestConfirmation);
    }

    #[test]
    fn test_decide_runtime_auto_unmount_unmounts_when_files_copied() {
        let decision = decide_runtime_auto_unmount(true, false, 2);
        assert_eq!(decision, RuntimeAutoUnmountDecision::UnmountNow);
    }

    #[tokio::test]
    async fn test_auto_unmount_session_disabled_internal_toggle() {
        let state = build_app_state();

        assert!(!is_auto_unmount_session_disabled_internal("task-1", &state).await);

        set_auto_unmount_session_disabled_internal("task-1", true, &state).await;
        assert!(is_auto_unmount_session_disabled_internal("task-1", &state).await);

        set_auto_unmount_session_disabled_internal("task-1", false, &state).await;
        assert!(!is_auto_unmount_session_disabled_internal("task-1", &state).await);
    }

    #[tokio::test]
    async fn test_prune_auto_unmount_session_disabled_tasks_removes_orphans() {
        let state = build_app_state();

        set_auto_unmount_session_disabled_internal("keep-task", true, &state).await;
        set_auto_unmount_session_disabled_internal("removed-task", true, &state).await;

        let valid_task_ids = HashSet::from(["keep-task".to_string()]);
        prune_auto_unmount_session_disabled_tasks(&valid_task_ids, &state).await;

        assert!(is_auto_unmount_session_disabled_internal("keep-task", &state).await);
        assert!(!is_auto_unmount_session_disabled_internal("removed-task", &state).await);
    }

    #[test]
    fn test_progress_phase_to_log_category_mapping() {
        use crate::logging::LogCategory;
        use crate::sync_engine::types::SyncProgressPhase;

        assert_eq!(
            progress_phase_to_log_category(&SyncProgressPhase::Copying),
            Some(LogCategory::FileCopied)
        );
        assert_eq!(
            progress_phase_to_log_category(&SyncProgressPhase::ScanningSource),
            None
        );
        assert_eq!(
            progress_phase_to_log_category(&SyncProgressPhase::ValidatingDryRun),
            None
        );
    }

    #[test]
    fn test_compute_volume_mount_diff() {
        let previous: HashSet<String> =
            ["/Volumes/USB_OLD".to_string(), "/Volumes/SD1".to_string()]
                .into_iter()
                .collect();
        let current: HashSet<String> = ["/Volumes/SD1".to_string(), "/Volumes/USB_NEW".to_string()]
            .into_iter()
            .collect();

        let (mounted, unmounted) = compute_volume_mount_diff(&previous, &current);

        assert_eq!(mounted, vec!["/Volumes/USB_NEW".to_string()]);
        assert_eq!(unmounted, vec!["/Volumes/USB_OLD".to_string()]);
    }

    #[test]
    fn test_volume_emit_debounce_immediate_and_trailing() {
        let debounce = Duration::from_millis(500);
        let base = Instant::now();
        let mut state = VolumeEmitDebounceState::new();

        // First event emits immediately.
        assert!(handle_volume_watch_event(&mut state, base, debounce));

        // Burst event inside debounce window does not emit immediately.
        assert!(!handle_volume_watch_event(
            &mut state,
            base + Duration::from_millis(100),
            debounce
        ));

        // Tick before debounce window ends should not emit.
        assert!(!handle_volume_watch_tick(
            &mut state,
            base + Duration::from_millis(450),
            debounce
        ));

        // Tick after debounce window ends emits one trailing refresh.
        assert!(handle_volume_watch_tick(
            &mut state,
            base + Duration::from_millis(650),
            debounce
        ));

        // No pending event means no extra emit.
        assert!(!handle_volume_watch_tick(
            &mut state,
            base + Duration::from_millis(900),
            debounce
        ));
    }

    #[test]
    fn test_volume_watch_next_tick_delay_only_when_trailing_pending() {
        let debounce = Duration::from_millis(500);
        let now = Instant::now();
        let mut state = VolumeEmitDebounceState::new();

        assert_eq!(volume_watch_next_tick_delay(&state, now, debounce), None);

        state.trailing_pending = true;
        state.last_emit_at = Some(now - Duration::from_millis(200));
        assert_eq!(
            volume_watch_next_tick_delay(&state, now, debounce),
            Some(Duration::from_millis(300))
        );

        state.last_emit_at = Some(now - Duration::from_millis(800));
        assert_eq!(
            volume_watch_next_tick_delay(&state, now, debounce),
            Some(Duration::from_millis(0))
        );
    }

    #[test]
    fn test_format_bytes_with_unit_systems() {
        assert_eq!(
            format_bytes_with_unit(1024, DataUnitSystem::Binary),
            "1.00 KiB"
        );
        assert_eq!(
            format_bytes_with_unit(1_073_741_824, DataUnitSystem::Binary),
            "1.00 GiB"
        );
        assert_eq!(
            format_bytes_with_unit(1000, DataUnitSystem::Decimal),
            "1.00 KB"
        );
        assert_eq!(
            format_bytes_with_unit(1_000_000_000, DataUnitSystem::Decimal),
            "1.00 GB"
        );
    }

    #[test]
    fn test_log_manager_functionality() {
        // Test LogManager directly without Tauri State
        let log_manager = LogManager::new(100);

        // Add a log
        log_manager.log("info", "Test message", None);

        // Verify log was added
        let logs = log_manager.get_logs(None);
        assert_eq!(logs.len(), 1);
        assert_eq!(logs[0].message, "Test message");
    }

    #[test]
    fn test_get_system_logs_via_manager() {
        let log_manager = LogManager::new(100);

        // Add some test logs
        log_manager.log("info", "Message 1", None);
        log_manager.log("warning", "Message 2", None);

        // Test get_logs
        let logs = log_manager.get_logs(None);

        assert_eq!(logs.len(), 2);
    }

    #[test]
    fn test_get_task_logs_via_manager() {
        let log_manager = LogManager::new(100);

        // Add logs for different tasks
        log_manager.log("info", "Task 1 message", Some("task1".to_string()));
        log_manager.log("info", "Task 2 message", Some("task2".to_string()));
        log_manager.log("info", "No task message", None);

        // Test get_logs with filter
        let task1_logs = log_manager.get_logs(Some("task1".to_string()));
        let task2_logs = log_manager.get_logs(Some("task2".to_string()));

        assert_eq!(task1_logs.len(), 1);
        assert_eq!(task2_logs.len(), 1);
        assert_eq!(task1_logs[0].task_id, Some("task1".to_string()));
    }

    #[test]
    fn test_record_runtime_validation_issue_writes_global_and_task_logs() {
        let state = build_app_state();
        let issue = RuntimeTaskValidationIssue {
            code: RuntimeTaskValidationCode::DuplicateTarget,
            task_id: Some("task-a".to_string()),
            task_name: Some("Task A".to_string()),
            conflicting_task_ids: vec!["task-b".to_string()],
            conflicting_task_names: vec!["Task B".to_string()],
            source: None,
            target: Some("/dst/shared".to_string()),
        };

        record_runtime_validation_issue(&issue, None, &state);

        let all_logs = state.log_manager.get_logs(None);
        assert_eq!(all_logs.len(), 3);
        assert_eq!(
            all_logs
                .iter()
                .filter(|entry| entry.category == crate::logging::LogCategory::ValidationError)
                .count(),
            3
        );

        let task_a_logs = state.log_manager.get_logs(Some("task-a".to_string()));
        let task_b_logs = state.log_manager.get_logs(Some("task-b".to_string()));
        assert_eq!(task_a_logs.len(), 1);
        assert_eq!(task_b_logs.len(), 1);
        let activity_logs = state.log_manager.get_activity_logs();
        assert_eq!(activity_logs.len(), 1);
        assert_eq!(
            activity_logs[0].category,
            crate::logging::LogCategory::ValidationError
        );
        assert_eq!(activity_logs[0].task_id, None);
    }

    #[test]
    fn test_runtime_validation_issue_log_message_includes_all_watch_cycle_participants() {
        let issue = RuntimeTaskValidationIssue {
            code: RuntimeTaskValidationCode::WatchCycle,
            task_id: Some("task-a".to_string()),
            task_name: Some("Task A".to_string()),
            conflicting_task_ids: vec!["task-b".to_string(), "task-c".to_string()],
            conflicting_task_names: vec!["Task B".to_string()],
            source: None,
            target: None,
        };

        let message = runtime_validation_issue_log_message(&issue);
        assert!(message.contains("'Task A'"));
        assert!(message.contains("'Task B'"));
        assert!(message.contains("'task-c'"));
    }

    #[test]
    fn test_log_manager_thread_safety() {
        // Test that LogManager is thread-safe
        let log_manager = LogManager::new(100);
        let log_manager_arc = Arc::new(log_manager);

        // Spawn multiple threads that log simultaneously
        let handles: Vec<_> = (0..10)
            .map(|i| {
                let lm = Arc::clone(&log_manager_arc) as Arc<LogManager>;
                std::thread::spawn(move || {
                    lm.log(
                        "info",
                        &format!("Thread {}", i),
                        Some(format!("thread_{}", i)),
                    );
                })
            })
            .collect();

        // Wait for all threads
        for handle in handles {
            handle.join().unwrap();
        }

        // Verify all logs were added
        let logs = log_manager_arc.get_logs(None);
        assert_eq!(logs.len(), 10);
    }

    #[test]
    fn test_log_manager_max_lines() {
        // Test that LogManager respects max lines limit
        let log_manager = LogManager::new(5);

        // Add more logs than max_lines
        for i in 0..10 {
            log_manager.log("info", &format!("Message {}", i), None);
        }

        // Should only have max_lines logs
        let logs = log_manager.get_logs(None);
        assert_eq!(logs.len(), 5);

        // Should have the most recent logs
        assert_eq!(logs[0].message, "Message 5");
        assert_eq!(logs[4].message, "Message 9");
    }
}
