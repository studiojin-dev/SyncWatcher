pub mod app_update;
pub mod apple_bridge;
pub mod camera_identity;
pub mod config_store;
pub mod control_plane;
pub mod copy_history;
pub mod distribution;
pub mod error_codes;
pub mod input_validation;
pub mod license;
pub mod license_validation;
pub mod logging;
pub mod mcp_jobs;
pub mod mcp_stdio;
pub mod network_mount;
pub mod path_validation;
pub mod proxy_layout;
pub mod recurring;
pub mod save_rules;
pub mod security_scoped;
pub mod supporter;
pub mod sync_engine;
pub mod system_integration;
mod tray_activity;
pub mod watcher;

#[cfg(test)]
mod lib_tests;

use chrono::Utc;
use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant, SystemTime};
use tauri::{
    ipc::{Channel, JavaScriptChannelId},
    AppHandle, Emitter, Manager, PhysicalSize, Size, Webview, WebviewUrl, WebviewWindow,
    WebviewWindowBuilder,
};
use tauri_plugin_autostart::{MacosLauncher, ManagerExt as _};
use tokio::sync::{Mutex, Notify, RwLock};
use tokio_util::sync::CancellationToken;

use sync_engine::{
    types::{
        DeleteOrphanResult, DryRunPhase, DryRunProgress, DryRunSummary, FileDiff, OrphanFile,
        SyncFileEntry, SyncProgressPhase, SyncResult, TargetNewerConflictCandidate,
        TargetPreflightInfo, TargetPreflightKind,
    },
    DryRunResult, ExtraSourcePath, SyncEngine, SyncOptions,
};
use system_integration::DiskMonitor;

use config_store::{
    apply_sync_task_update, build_sync_task_record, default_exclusion_set_records,
    settings_snapshot_from_store, validate_exclusion_sets, validate_save_rule_templates,
    AppSettings, ConfigStore, ConfigStoreChangedEvent, ConfigStoreError, DeleteResultEnvelope,
    ExclusionSetEnvelope, ExclusionSetRecord, ExclusionSetsEnvelope, McpSettingsPatch,
    NetworkMountRecord, NewSyncTaskRecord, SaveRuleTemplateEnvelope, SaveRuleTemplatesEnvelope,
    SettingsEnvelope, SourceIdentitySnapshot, SyncTaskEnvelope, SyncTaskRecord, SyncTasksEnvelope,
    UpdateSettingsPayload, UpdateSyncTaskRequest,
};
use control_plane::{ControlPlaneHandle, ControlPlaneRequest, ControlPlaneResponse};
use copy_history::{CopyHistoryLedger, CopyHistoryStore};
use distribution::{AppStoreUpdateCheckResult, DistributionInfo};
use license::generate_licenses_report;
use logging::{
    add_log, get_system_logs, get_task_logs, LogCategory, LogManager, DEFAULT_MAX_LOG_LINES,
};
use mcp_jobs::{McpJobKind, McpJobProgress, McpJobRecord, McpJobRegistry, McpJobStatus};
use network_mount::{NetworkMountCapturePayload, NetworkMountRole};
use recurring::{
    next_scheduled_fire_at, supported_timezone_names, validate_guided_preset_compatible_schedules,
    validate_strict_recurring_schedule_ids, RecurringScheduleHistoryDetailEntry,
    RecurringScheduleHistoryEntry, RecurringScheduleHistoryStatus, RecurringScheduleHistoryStore,
    RecurringScheduleRecord,
};
use save_rules::{SaveRulePreviewEntry, SaveRuleTemplateRecord};
use security_scoped::{CapturedPathAccess, LegacyImportStatus, SecurityScopedAccessManager};

use watcher::{WatchEvent, WatcherManager};

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct McpStdioConfigExample {
    command: String,
    args: Vec<String>,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct OwnerLicenseRefreshSnapshot {
    ok: bool,
    status: Option<supporter::SupporterStatus>,
    error: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct OwnerLicenseDebugSnapshot {
    app_support_dir: String,
    marker_path: String,
    license_state_path: String,
    distribution: DistributionInfo,
    cached_supporter_status: supporter::SupporterStatus,
    cached_license_status: license_validation::LicenseStatus,
    cached_license_state: Option<license_validation::LicenseState>,
    refresh_supporter_status: OwnerLicenseRefreshSnapshot,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct OwnerLicenseDebugAccess {
    marker_path: PathBuf,
}

// Consolidated progress state (prevents race conditions and deadlocks)
struct SyncProgressStateInner {
    last_emit_time: Instant,
    last_log_key: String,
    log_buffer: Vec<logging::LogEntry>,
    last_log_emit_time: Instant,
}

impl SyncProgressStateInner {
    fn new() -> Self {
        Self {
            last_emit_time: Instant::now(),
            last_log_key: String::new(),
            log_buffer: Vec::with_capacity(50), // Buffer size 50
            last_log_emit_time: Instant::now(),
        }
    }
}

#[derive(Clone)]
struct SyncProgressState {
    inner: Arc<Mutex<SyncProgressStateInner>>,
}

impl SyncProgressState {
    fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(SyncProgressStateInner::new())),
        }
    }

    fn should_update_file(&self, category: &LogCategory, current_file: &str) -> bool {
        let state = self.inner.try_lock();
        if let Ok(mut state) = state {
            let key = format!("{category:?}:{current_file}");
            if state.last_log_key != key {
                state.last_log_key = key;
                true
            } else {
                false
            }
        } else {
            // Lock poisoned - log and skip update
            false
        }
    }

    fn should_emit_progress(&self) -> bool {
        let state = self.inner.try_lock();
        if let Ok(mut state) = state {
            if state.last_emit_time.elapsed() >= Duration::from_millis(100) {
                state.last_emit_time = Instant::now();
                true
            } else {
                false
            }
        } else {
            // Lock poisoned - don't emit to prevent cascading failures
            false
        }
    }

    fn add_log(&self, entry: logging::LogEntry) -> Option<Vec<logging::LogEntry>> {
        let state = self.inner.try_lock();
        if let Ok(mut state) = state {
            state.log_buffer.push(entry);

            // Flush if buffer full or time elapsed (200ms)
            if state.log_buffer.len() >= 50
                || state.last_log_emit_time.elapsed() >= Duration::from_millis(200)
            {
                state.last_log_emit_time = Instant::now();
                let batch = std::mem::replace(&mut state.log_buffer, Vec::with_capacity(50));
                Some(batch)
            } else {
                None
            }
        } else {
            None
        }
    }

    // Force flush remaining logs
    fn flush_logs(&self) -> Option<Vec<logging::LogEntry>> {
        let state = self.inner.try_lock();
        if let Ok(mut state) = state {
            if state.log_buffer.is_empty() {
                None
            } else {
                let batch = std::mem::replace(&mut state.log_buffer, Vec::with_capacity(50));
                Some(batch)
            }
        } else {
            None
        }
    }
}

const DRY_RUN_PROGRESS_EMIT_INTERVAL: Duration = Duration::from_millis(100);
const DRY_RUN_DIFF_BATCH_EMIT_INTERVAL: Duration = Duration::from_millis(200);
const DRY_RUN_DIFF_BATCH_MAX_SIZE: usize = 50;
const SYNC_FILE_BATCH_EMIT_INTERVAL: Duration = Duration::from_millis(200);
const SYNC_FILE_BATCH_MAX_SIZE: usize = 50;
/// 여러 소스를 가진 작업에서 소스가 연결되지 않았을 때의 오류 접두사 (ADR-0039). 프론트엔드가 이 접두사로 구분한다.
const SOURCE_NOT_CONNECTED_ERROR: &str = "Source not connected:";
const DRY_RUN_ARTIFACT_STALE_ERROR: &str =
    "Dry Run result is stale. Run Dry Run again before syncing.";
const DRY_RUN_ARTIFACT_MISSING_ERROR: &str =
    "No reusable Dry Run result is available. Run Dry Run again before syncing.";
const SYNC_CANCELLED_BY_USER_ERROR: &str = "Operation cancelled by user";

struct DryRunLiveStateInner {
    last_progress_emit_at: Instant,
    pending_diff_since: Option<Instant>,
    pending_diffs: Vec<FileDiff>,
    latest_progress: Option<DryRunProgress>,
}

impl DryRunLiveStateInner {
    fn new() -> Self {
        Self {
            last_progress_emit_at: Instant::now() - DRY_RUN_PROGRESS_EMIT_INTERVAL,
            pending_diff_since: None,
            pending_diffs: Vec::with_capacity(DRY_RUN_DIFF_BATCH_MAX_SIZE),
            latest_progress: None,
        }
    }
}

#[derive(Clone)]
struct DryRunLiveState {
    inner: Arc<StdMutex<DryRunLiveStateInner>>,
}

impl DryRunLiveState {
    fn new() -> Self {
        Self {
            inner: Arc::new(StdMutex::new(DryRunLiveStateInner::new())),
        }
    }

    fn record_progress(
        &self,
        progress: DryRunProgress,
        now: Instant,
    ) -> (
        Option<DryRunProgress>,
        Option<(Vec<FileDiff>, DryRunProgress)>,
    ) {
        let Ok(mut state) = self.inner.lock() else {
            return (None, None);
        };

        state.latest_progress = Some(progress.clone());

        let batch = if let Some(pending_since) = state.pending_diff_since {
            if now.duration_since(pending_since) >= DRY_RUN_DIFF_BATCH_EMIT_INTERVAL
                && !state.pending_diffs.is_empty()
            {
                state.pending_diff_since = None;
                Some((
                    std::mem::replace(
                        &mut state.pending_diffs,
                        Vec::with_capacity(DRY_RUN_DIFF_BATCH_MAX_SIZE),
                    ),
                    progress.clone(),
                ))
            } else {
                None
            }
        } else {
            None
        };

        let should_emit_progress =
            now.duration_since(state.last_progress_emit_at) >= DRY_RUN_PROGRESS_EMIT_INTERVAL;
        let emitted_progress = if should_emit_progress {
            state.last_progress_emit_at = now;
            Some(progress)
        } else {
            None
        };

        (emitted_progress, batch)
    }

    fn record_diff(
        &self,
        diff: FileDiff,
        progress: DryRunProgress,
        now: Instant,
    ) -> Option<(Vec<FileDiff>, DryRunProgress)> {
        let Ok(mut state) = self.inner.lock() else {
            return None;
        };

        state.latest_progress = Some(progress.clone());
        if state.pending_diffs.is_empty() {
            state.pending_diff_since = Some(now);
        }

        state.pending_diffs.push(diff);

        if state.pending_diffs.len() >= DRY_RUN_DIFF_BATCH_MAX_SIZE {
            state.pending_diff_since = None;
            return Some((
                std::mem::replace(
                    &mut state.pending_diffs,
                    Vec::with_capacity(DRY_RUN_DIFF_BATCH_MAX_SIZE),
                ),
                progress,
            ));
        }

        None
    }

    fn flush_pending_diffs(
        &self,
        progress: DryRunProgress,
    ) -> Option<(Vec<FileDiff>, DryRunProgress)> {
        let Ok(mut state) = self.inner.lock() else {
            return None;
        };

        if state.pending_diffs.is_empty() {
            return None;
        }

        state.pending_diff_since = None;
        Some((
            std::mem::replace(
                &mut state.pending_diffs,
                Vec::with_capacity(DRY_RUN_DIFF_BATCH_MAX_SIZE),
            ),
            progress,
        ))
    }

    fn latest_progress(&self) -> Option<DryRunProgress> {
        let Ok(state) = self.inner.lock() else {
            return None;
        };

        state.latest_progress.clone()
    }
}

struct SyncLiveStateInner {
    pending_entries_since: Option<Instant>,
    pending_entries: Vec<SyncFileEntry>,
}

impl SyncLiveStateInner {
    fn new() -> Self {
        Self {
            pending_entries_since: None,
            pending_entries: Vec::with_capacity(SYNC_FILE_BATCH_MAX_SIZE),
        }
    }
}

#[derive(Clone)]
struct SyncLiveState {
    inner: Arc<StdMutex<SyncLiveStateInner>>,
}

impl SyncLiveState {
    fn new() -> Self {
        Self {
            inner: Arc::new(StdMutex::new(SyncLiveStateInner::new())),
        }
    }

    fn record_entry(&self, entry: SyncFileEntry, now: Instant) -> Option<Vec<SyncFileEntry>> {
        let Ok(mut state) = self.inner.lock() else {
            return None;
        };

        if state.pending_entries.is_empty() {
            state.pending_entries_since = Some(now);
        }

        state.pending_entries.push(entry);

        let should_flush_timed = state.pending_entries_since.is_some_and(|started_at| {
            now.duration_since(started_at) >= SYNC_FILE_BATCH_EMIT_INTERVAL
        });
        let should_flush_sized = state.pending_entries.len() >= SYNC_FILE_BATCH_MAX_SIZE;

        if should_flush_timed || should_flush_sized {
            state.pending_entries_since = None;
            return Some(std::mem::replace(
                &mut state.pending_entries,
                Vec::with_capacity(SYNC_FILE_BATCH_MAX_SIZE),
            ));
        }

        None
    }

    fn flush_pending_entries(&self) -> Option<Vec<SyncFileEntry>> {
        let Ok(mut state) = self.inner.lock() else {
            return None;
        };

        if state.pending_entries.is_empty() {
            return None;
        }

        state.pending_entries_since = None;
        Some(std::mem::replace(
            &mut state.pending_entries,
            Vec::with_capacity(SYNC_FILE_BATCH_MAX_SIZE),
        ))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum DryRunRootSnapshot {
    ExistingCanonical(String),
    MissingResolved(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DryRunCandidatePathSnapshot {
    exists: bool,
    size: Option<u64>,
    modified_unix_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DryRunArtifactCandidate {
    /// 추가 소스의 정규화된 루트. `None`이면 기본 소스다.
    source_root: Option<PathBuf>,
    relative_path: PathBuf,
    /// 타깃 루트 기준 상대 경로 (저장 규칙 적용 후). `None`이면 `relative_path`와 같다.
    target_relative_path: Option<PathBuf>,
    source: DryRunCandidatePathSnapshot,
    target: DryRunCandidatePathSnapshot,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DryRunTaskConfigSnapshot {
    source: String,
    /// 이번 실행에 쓴 추가 소스 (소스 순서, 정규화된 루트).
    extra_sources: Vec<(usize, String)>,
    target: String,
    checksum_mode: bool,
    exclude_patterns: Vec<String>,
    save_rule: Option<SaveRuleTemplateRecord>,
}

#[derive(Debug, Clone)]
struct DryRunArtifact {
    config: DryRunTaskConfigSnapshot,
    source_root: DryRunRootSnapshot,
    target_root: DryRunRootSnapshot,
    result: DryRunResult,
    target_newer_conflicts: Vec<TargetNewerConflictCandidate>,
    candidates: Vec<DryRunArtifactCandidate>,
    /// 계획에 쓴 복사 기록의 지문(타깃 폴더 식별자와 항목 전체). 기록을 쓰지 않았으면 `None`
    /// (ADR-0040). 다르면 계획 뒤에 기록이나 타깃 폴더가 바뀐 것이다.
    copy_history_fingerprint: Option<String>,
}

#[derive(Clone)]
pub struct AppState {
    config_store: Arc<ConfigStore>,
    log_manager: Arc<LogManager>,
    /// task log batch channel subscriptions
    task_log_batch_subscriptions: Arc<StdMutex<HashMap<String, TaskLogBatchSubscription>>>,
    /// task log batch subscription id sequence
    task_log_batch_subscription_seq: Arc<AtomicU64>,
    /// 현재 실행 중인 작업들의 취소 토큰 맵 (task_id -> CancellationToken)
    cancel_tokens: Arc<RwLock<HashMap<String, CancellationToken>>>,
    /// 현재 실행 중인 dry-run 작업들의 취소 토큰 맵 (task_id -> CancellationToken)
    dry_run_cancel_tokens: Arc<RwLock<HashMap<String, CancellationToken>>>,
    /// 현재 실행 중인 dry-run task 집합
    dry_running_tasks: Arc<RwLock<HashSet<String>>>,
    /// task별 최신 dry-run 재사용 artifact
    dry_run_artifacts: Arc<RwLock<HashMap<String, DryRunArtifact>>>,
    /// 파일 시스템 감시 매니저
    watcher_manager: Arc<RwLock<WatcherManager>>,
    /// 프론트엔드에서 전달된 최신 런타임 설정
    runtime_config: Arc<RwLock<RuntimeConfigPayload>>,
    /// 현재 동기화 실행 중인 태스크 집합 (중복 실행 방지)
    syncing_tasks: Arc<RwLock<HashSet<String>>>,
    /// 런타임 동기화 대기 큐
    runtime_sync_queue: Arc<RwLock<VecDeque<String>>>,
    /// 큐에 올라간 태스크 집합 (중복 enqueue 방지)
    queued_sync_tasks: Arc<RwLock<HashSet<String>>>,
    /// syncing 중 추가 변경이 감지된 태스크 집합 (1회 재실행 보장)
    runtime_pending_sync_tasks: Arc<RwLock<HashSet<String>>>,
    /// 런타임 큐 디스패처 실행 여부
    runtime_dispatcher_running: Arc<Mutex<bool>>,
    /// 런타임 큐 디스패처 재평가 알림
    runtime_dispatcher_wakeup: Arc<Notify>,
    /// 런타임 동기화 슬롯 해제 알림
    runtime_sync_slot_released: Arc<Notify>,
    /// 동기화 슬롯 획득 알림 (메뉴막대 아이콘 애니메이션 시작)
    tray_activity_wakeup: Arc<Notify>,
    /// watched source downstream release settle deadline
    runtime_chain_settle_until: Arc<RwLock<HashMap<String, Instant>>>,
    /// 현재 target path에 write 중인 producer 집합
    runtime_active_producers: Arc<RwLock<HashMap<String, RuntimeActiveProducer>>>,
    /// 초기 watchMode 일괄 동기화 실행 여부
    runtime_initial_watch_bootstrapped: Arc<AtomicBool>,
    /// runtime config 적용 직렬화 락 (last-write-wins 보장)
    runtime_config_apply_lock: Arc<Mutex<()>>,
    /// 런타임이 관리 중인 watcher source 추적 (task_id -> source)
    runtime_watch_sources: Arc<RwLock<HashMap<String, String>>>,
    /// auto-unmount 세션 비활성화 task 집합 (앱 재시작 시 초기화)
    auto_unmount_session_disabled_tasks: Arc<RwLock<HashSet<String>>>,
    /// 타겟 최신 파일 충돌 검토 세션
    conflict_review_sessions: Arc<RwLock<HashMap<String, ConflictReviewSession>>>,
    /// 충돌 세션/랜덤 토큰 생성 시퀀스
    conflict_review_seq: Arc<AtomicU64>,
    /// task 단위의 상호배타 operation 락
    active_task_operations: Arc<RwLock<HashMap<String, TaskOperationKind>>>,
    /// 정기 실행 히스토리 저장소
    recurring_schedule_history_store: Arc<RecurringScheduleHistoryStore>,
    /// 작업별 복사 기록 (ADR-0040)
    copy_history_store: Arc<CopyHistoryStore>,
    /// 정기 실행 스케줄러 재평가 알림
    recurring_scheduler_wakeup: Arc<Notify>,
    /// 로컬 MCP control plane listener 상태
    control_plane_handle: Arc<Mutex<Option<ControlPlaneHandle>>>,
    /// MCP 장기 작업 상태 저장소
    mcp_jobs: Arc<McpJobRegistry>,
    /// MCP job id 시퀀스
    mcp_job_seq: Arc<AtomicU64>,
    /// App Sandbox security-scoped bookmark 활성화 상태
    security_scoped_access_manager: Arc<SecurityScopedAccessManager>,
}

#[derive(Default)]
struct AppExitControl {
    allow_force_exit: AtomicBool,
}

const AUTOSTART_ARG: &str = "--autostart";
const OWNER_LICENSE_DEBUG_ARG_PREFIX: &str = "--owner-license-debug=";
const OWNER_LICENSE_DEBUG_MARKER_FILE: &str = ".owner-license-debug";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AutostartLaunchDecision {
    pub argv_present: bool,
    pub autolaunch_enabled: Option<bool>,
    pub hidden_start_accepted: bool,
    pub reject_reason: Option<&'static str>,
    pub status_error: Option<String>,
}

impl AutostartLaunchDecision {
    fn hidden_start_status(&self) -> &'static str {
        if self.hidden_start_accepted {
            "accepted"
        } else if self.argv_present {
            "rejected"
        } else {
            "not_requested"
        }
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct RuntimeConfigPayload {
    #[serde(default)]
    tasks: Vec<RuntimeSyncTask>,
    #[serde(default)]
    exclusion_sets: Vec<RuntimeExclusionSet>,
    #[serde(default)]
    save_rule_templates: Vec<SaveRuleTemplateRecord>,
    #[serde(default)]
    settings: RuntimeSettings,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct RuntimeSettings {
    #[serde(default = "default_data_unit_system")]
    data_unit_system: DataUnitSystem,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct RuntimeSyncTask {
    id: String,
    name: String,
    source: String,
    /// 추가 소스 설정 값들 (ADR-0039).
    #[serde(default)]
    extra_sources: Vec<String>,
    target: String,
    #[serde(default)]
    checksum_mode: bool,
    #[serde(default)]
    watch_mode: bool,
    #[serde(default)]
    auto_unmount: bool,
    #[serde(default = "default_verify_after_copy")]
    verify_after_copy: bool,
    #[serde(default)]
    exclusion_sets: Vec<String>,
    #[serde(default)]
    save_rule_id: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct RuntimeExclusionSet {
    id: String,
    name: String,
    #[serde(default)]
    patterns: Vec<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, schemars::JsonSchema, Default)]
#[serde(rename_all = "camelCase")]
struct RuntimeState {
    watching_tasks: Vec<String>,
    syncing_tasks: Vec<String>,
    queued_tasks: Vec<String>,
    dry_running_tasks: Vec<String>,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct RuntimeWatchStateEvent {
    task_id: String,
    watching: bool,
    reason: Option<String>,
}

#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
enum SyncEventOrigin {
    Manual,
    Watch,
    Scheduled,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct RuntimeSyncStateEvent {
    task_id: String,
    syncing: bool,
    origin: SyncEventOrigin,
    reason: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct RuntimeSyncQueueStateEvent {
    task_id: String,
    queued: bool,
    reason: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct RuntimeDryRunStateEvent {
    task_id: String,
    dry_running: bool,
    reason: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct SyncProgressEvent {
    task_id: String,
    origin: SyncEventOrigin,
    phase: SyncProgressPhase,
    message: String,
    current: u64,
    total: u64,
    processed_bytes: u64,
    total_bytes: u64,
    current_file_bytes_copied: u64,
    current_file_total_bytes: u64,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct SyncFileBatchEvent {
    task_id: String,
    origin: SyncEventOrigin,
    entries: Vec<SyncFileEntry>,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct SyncSessionFinishedEvent {
    task_id: String,
    origin: SyncEventOrigin,
    status: String,
    files_copied: u64,
    bytes_copied: u64,
    errors: Vec<sync_engine::types::SyncError>,
    conflict_count: usize,
    has_pending_conflicts: bool,
    #[serde(rename = "targetPreflight")]
    target_preflight: Option<TargetPreflightInfo>,
    reason: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct DryRunProgressEvent {
    task_id: String,
    phase: DryRunPhase,
    message: String,
    current: u64,
    total: u64,
    processed_bytes: u64,
    total_bytes: u64,
    summary: DryRunSummary,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct DryRunDiffBatchEvent {
    task_id: String,
    phase: DryRunPhase,
    message: String,
    summary: DryRunSummary,
    diffs: Vec<FileDiff>,
    #[serde(rename = "targetPreflight")]
    target_preflight: Option<TargetPreflightInfo>,
}

#[derive(Clone)]
struct TaskLogBatchSubscription {
    task_id: String,
    batch_channel: Channel<logging::LogBatchEvent>,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct RuntimeAutoUnmountRequestEvent {
    task_id: String,
    task_name: String,
    source: String,
    /// 함께 unmount할 추가 UUID 소스들 (ADR-0039).
    extra_sources: Vec<String>,
    files_copied: u64,
    bytes_copied: u64,
    reason: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TaskOperationKind {
    Sync,
    DryRun,
    OrphanScan,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConfigStoreScopeKind {
    Settings,
    SyncTasks,
    ExclusionSets,
    SaveRuleTemplates,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConfigStoreFileScope {
    Settings,
    SyncTasks,
    ExclusionSets,
    SaveRuleTemplates,
}

impl ConfigStoreFileScope {
    fn parse(value: &str) -> Result<Self, String> {
        match value {
            "settings" => Ok(Self::Settings),
            "syncTasks" => Ok(Self::SyncTasks),
            "exclusionSets" => Ok(Self::ExclusionSets),
            "saveRuleTemplates" => Ok(Self::SaveRuleTemplates),
            _ => Err(format!("Unsupported config store scope: {value}")),
        }
    }

    fn event_scope(self) -> &'static str {
        match self {
            Self::Settings => "settings",
            Self::SyncTasks => "syncTasks",
            Self::ExclusionSets => "exclusionSets",
            Self::SaveRuleTemplates => "saveRuleTemplates",
        }
    }

    fn file_path(self, store: &ConfigStore) -> PathBuf {
        match self {
            Self::Settings => store.settings_file_path(),
            Self::SyncTasks => store.tasks_file_path(),
            Self::ExclusionSets => store.exclusion_sets_file_path(),
            Self::SaveRuleTemplates => store.save_rule_templates_file_path(),
        }
    }
}

fn path_contains_parent_component(path: &Path) -> bool {
    path.components()
        .any(|component| matches!(component, Component::ParentDir))
}

fn config_store_file_scope_for_exact_path(
    path: &Path,
    store: &ConfigStore,
) -> Option<ConfigStoreFileScope> {
    if path == store.settings_file_path().as_path() {
        return Some(ConfigStoreFileScope::Settings);
    }
    if path == store.tasks_file_path().as_path() {
        return Some(ConfigStoreFileScope::SyncTasks);
    }
    if path == store.exclusion_sets_file_path().as_path() {
        return Some(ConfigStoreFileScope::ExclusionSets);
    }
    if path == store.save_rule_templates_file_path().as_path() {
        return Some(ConfigStoreFileScope::SaveRuleTemplates);
    }
    None
}

fn validate_legacy_config_store_file_path(
    path: &Path,
    store: &ConfigStore,
) -> Result<(ConfigStoreFileScope, PathBuf), String> {
    if !path.is_absolute() {
        return Err("Only absolute config store paths are allowed".to_string());
    }
    if path_contains_parent_component(path) {
        return Err("Config store paths cannot contain parent-directory components".to_string());
    }

    let Some(scope) = config_store_file_scope_for_exact_path(path, store) else {
        return Err("Access denied: path is not a managed config store file".to_string());
    };

    Ok((scope, path.to_path_buf()))
}

fn validate_legacy_config_store_dir_path(
    path: &Path,
    store: &ConfigStore,
) -> Result<PathBuf, String> {
    if !path.is_absolute() {
        return Err("Only absolute config store paths are allowed".to_string());
    }
    if path_contains_parent_component(path) {
        return Err("Config store paths cannot contain parent-directory components".to_string());
    }
    if path != store.config_dir() {
        return Err("Access denied: path is not the managed config directory".to_string());
    }

    Ok(path.to_path_buf())
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
enum CloseRequestSource {
    WindowClose,
    CmdQuit,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct CloseRequestedEvent {
    source: CloseRequestSource,
}

const APP_CHECK_FOR_UPDATES_MENU_ID: &str = "app-check-for-updates";
const APP_CHECK_FOR_UPDATES_EVENT: &str = "app-check-for-updates-requested";

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
enum ConflictSessionOrigin {
    Manual,
    Watch,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
enum ConflictItemStatus {
    Pending,
    ForceCopied,
    SafeCopied,
    Skipped,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConflictFileInfo {
    size: u64,
    modified_unix_ms: Option<i64>,
    created_unix_ms: Option<i64>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct TargetNewerConflictItem {
    id: String,
    relative_path: String,
    source_path: String,
    target_path: String,
    source: ConflictFileInfo,
    target: ConflictFileInfo,
    status: ConflictItemStatus,
    note: Option<String>,
    resolved_at_unix_ms: Option<i64>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConflictReviewSession {
    id: String,
    task_id: String,
    task_name: String,
    source_root: String,
    target_root: String,
    origin: ConflictSessionOrigin,
    created_at_unix_ms: i64,
    items: Vec<TargetNewerConflictItem>,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct ConflictSessionSummary {
    id: String,
    task_id: String,
    task_name: String,
    source_root: String,
    target_root: String,
    origin: ConflictSessionOrigin,
    created_at_unix_ms: i64,
    total_count: usize,
    pending_count: usize,
    resolved_count: usize,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct ConflictSessionDetail {
    id: String,
    task_id: String,
    task_name: String,
    source_root: String,
    target_root: String,
    origin: ConflictSessionOrigin,
    created_at_unix_ms: i64,
    total_count: usize,
    pending_count: usize,
    resolved_count: usize,
    items: Vec<TargetNewerConflictItem>,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct ConflictReviewQueueChangedEvent {
    sessions: Vec<ConflictSessionSummary>,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct ConflictReviewOpenSessionEvent {
    session_id: String,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct ConflictReviewSessionUpdatedEvent {
    session_id: String,
    pending_count: usize,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
enum ConflictResolutionAction {
    ForceCopy,
    RenameThenCopy,
    Skip,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConflictResolutionRequest {
    item_id: String,
    action: ConflictResolutionAction,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct ConflictResolutionFailure {
    item_id: String,
    message: String,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct ConflictResolutionResult {
    session_id: String,
    requested_count: usize,
    processed_count: usize,
    pending_count: usize,
    failures: Vec<ConflictResolutionFailure>,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct CloseConflictReviewSessionResult {
    closed: bool,
    had_pending: bool,
    skipped_count: usize,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct SyncExecutionResult {
    sync_result: SyncResult,
    conflict_session_id: Option<String>,
    conflict_count: usize,
    has_pending_conflicts: bool,
    target_preflight: Option<TargetPreflightInfo>,
    #[serde(skip_serializing)]
    recurring_history_detail_entries: Vec<RecurringScheduleHistoryDetailEntry>,
}

#[derive(Debug, Clone)]
struct SyncExecutionFailure {
    error_detail: String,
    recurring_history_detail_entries: Vec<RecurringScheduleHistoryDetailEntry>,
}

impl SyncExecutionFailure {
    fn new(error_detail: String) -> Self {
        Self {
            error_detail,
            recurring_history_detail_entries: Vec::new(),
        }
    }
}

#[derive(Debug, Clone)]
struct ValidatedRuntimeTask {
    id: String,
    name: String,
    /// 기본 소스와 추가 소스들의 비교 키.
    source_keys: Vec<String>,
    target_key: String,
    watch_mode: bool,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
enum RuntimeTaskValidationCode {
    SourceTargetOverlap,
    SourceSourceOverlap,
    DuplicateTarget,
    TargetSubdirConflict,
    WatchCycle,
    InvalidInput,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct RuntimeTaskValidationIssue {
    code: RuntimeTaskValidationCode,
    task_id: Option<String>,
    task_name: Option<String>,
    conflicting_task_ids: Vec<String>,
    conflicting_task_names: Vec<String>,
    source: Option<String>,
    target: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct RuntimeTaskValidationResult {
    ok: bool,
    issue: Option<RuntimeTaskValidationIssue>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RuntimeProducerKind {
    WatchSync,
    ManualSync,
    ConflictForceCopy,
    ConflictRenameThenCopy,
}

#[derive(Debug, Clone)]
struct RuntimeActiveProducer {
    producer_id: String,
    kind: RuntimeProducerKind,
    target_key: String,
}

#[derive(Debug, Clone)]
struct RuntimeDispatchSelection {
    candidate_task_id: Option<String>,
    next_deadline: Option<Instant>,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct ConflictPreviewPayload {
    kind: String,
    source_text: Option<String>,
    target_text: Option<String>,
    source_truncated: bool,
    target_truncated: bool,
}

const RUNTIME_SYNC_MAX_CONCURRENCY: usize = 2;
const RUNTIME_DOWNSTREAM_SETTLE_WINDOW: Duration = Duration::from_millis(500);

fn default_verify_after_copy() -> bool {
    true
}

fn default_data_unit_system() -> DataUnitSystem {
    DataUnitSystem::Binary
}

fn is_uuid_source(source: &str, source_type: Option<config_store::SyncTaskSourceType>) -> bool {
    match source_type {
        Some(config_store::SyncTaskSourceType::Uuid) => true,
        Some(config_store::SyncTaskSourceType::Path) => false,
        None => has_uuid_source_prefix(source),
    }
}

fn normalize_optional_bookmark(value: Option<String>) -> Option<String> {
    value.and_then(|value| {
        if value.trim().is_empty() {
            None
        } else {
            Some(value)
        }
    })
}

fn normalize_sync_task_record(
    mut task: SyncTaskRecord,
) -> Result<SyncTaskRecord, ConfigStoreError> {
    task.source_bookmark = normalize_optional_bookmark(task.source_bookmark);
    task.target_bookmark = normalize_optional_bookmark(task.target_bookmark);
    task.source_network_mount = config_store::normalize_network_mount(task.source_network_mount)?;
    task.target_network_mount = config_store::normalize_network_mount(task.target_network_mount)?;

    if matches!(
        task.source_type.clone(),
        Some(config_store::SyncTaskSourceType::Path) | None
    ) {
        task.source_uuid = None;
        task.source_uuid_type = None;
        task.source_sub_path = None;
        task.source_identity = None;
    }

    task.extra_sources = task
        .extra_sources
        .into_iter()
        .map(config_store::normalize_extra_source)
        .collect::<Result<_, _>>()?;

    task.auto_unmount = task.auto_unmount
        && task.watch_mode
        && is_uuid_source(&task.source, task.source_type.clone());
    Ok(task)
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct NetworkCredentialPayload {
    password: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KeychainCredentialAction {
    KeepExisting,
    DeleteExisting,
    StoreNew,
}

#[derive(Debug, Clone)]
struct KeychainCredentialOperation {
    role: NetworkMountRole,
    action: KeychainCredentialAction,
    new_password: Option<String>,
    previous_secret: Option<String>,
}

fn to_runtime_task_record(task: &SyncTaskRecord) -> RuntimeSyncTask {
    RuntimeSyncTask {
        id: task.id.clone(),
        name: task.name.clone(),
        source: task.source.clone(),
        extra_sources: task
            .extra_sources
            .iter()
            .map(|extra| extra.source.clone())
            .collect(),
        target: task.target.clone(),
        checksum_mode: task.checksum_mode,
        watch_mode: task.watch_mode,
        auto_unmount: task.auto_unmount && is_uuid_source(&task.source, task.source_type.clone()),
        verify_after_copy: task.verify_after_copy,
        exclusion_sets: task.exclusion_sets.clone(),
        save_rule_id: task.save_rule_id.clone(),
    }
}

fn to_runtime_exclusion_set_record(set: &ExclusionSetRecord) -> RuntimeExclusionSet {
    RuntimeExclusionSet {
        id: set.id.clone(),
        name: set.name.clone(),
        patterns: set.patterns.clone(),
    }
}

fn to_runtime_settings_record(settings: &AppSettings) -> RuntimeSettings {
    RuntimeSettings {
        data_unit_system: settings.data_unit_system,
    }
}

fn validate_settings_record(settings: &AppSettings) -> Result<(), String> {
    if settings.language.trim().is_empty() {
        return Err("Settings.language cannot be empty".to_string());
    }

    if !(100..=100_000).contains(&settings.max_log_lines) {
        return Err("Settings.maxLogLines must be between 100 and 100000".to_string());
    }

    Ok(())
}

fn validate_sync_task_records(tasks: &[SyncTaskRecord]) -> Result<(), String> {
    for task in tasks {
        if task.name.trim().is_empty() {
            return Err("Task name cannot be empty".to_string());
        }
    }

    let runtime_tasks: Vec<RuntimeSyncTask> = tasks.iter().map(to_runtime_task_record).collect();
    validate_runtime_tasks(&runtime_tasks)
}

fn config_store_error_to_string(error: config_store::ConfigStoreError) -> String {
    error.to_tauri_error_string()
}

async fn current_settings_snapshot(
    app: &tauri::AppHandle,
    state: &AppState,
) -> Result<config_store::SettingsSnapshot, String> {
    let settings = state
        .config_store
        .load_settings()
        .map_err(config_store_error_to_string)?;
    settings_snapshot_from_store(app, settings)
        .await
        .map_err(config_store_error_to_string)
}

fn current_mcp_auth_token(state: &AppState) -> Result<String, String> {
    state
        .config_store
        .load_settings()
        .map_err(config_store_error_to_string)?
        .mcp_auth_token
        .filter(|token| !token.trim().is_empty())
        .ok_or_else(|| {
            "MCP auth token is unavailable. Open SyncWatcher and regenerate the MCP token from Help or Settings."
                .to_string()
        })
}

fn build_mcp_stdio_config_example(command: PathBuf, auth_token: String) -> McpStdioConfigExample {
    McpStdioConfigExample {
        command: command.to_string_lossy().into_owned(),
        args: vec![
            "--mcp-stdio".to_string(),
            "--mcp-token".to_string(),
            auth_token,
        ],
    }
}

fn validate_control_plane_auth(
    request: &ControlPlaneRequest,
    state: &AppState,
) -> Result<(), String> {
    let expected = current_mcp_auth_token(state)?;
    let provided = request
        .auth_token
        .as_deref()
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .ok_or_else(|| {
            "MCP auth token missing. Copy the SyncWatcher MCP config example and retry with the current token."
                .to_string()
        })?;

    if provided != expected {
        return Err(
            "MCP auth token mismatch. Refresh the SyncWatcher MCP config example or regenerate the token, then retry."
                .to_string(),
        );
    }

    Ok(())
}

fn emit_config_store_changed(app: &tauri::AppHandle, scopes: &[&str]) {
    let _ = app.emit(
        "config-store-changed",
        &ConfigStoreChangedEvent {
            scopes: scopes.iter().map(|scope| (*scope).to_string()).collect(),
        },
    );
}

fn config_store_scope_for_path(path: &Path, state: &AppState) -> Option<ConfigStoreScopeKind> {
    let settings_path = state.config_store.settings_file_path();
    if path == settings_path.as_path() {
        return Some(ConfigStoreScopeKind::Settings);
    }

    let tasks_path = state.config_store.tasks_file_path();
    if path == tasks_path.as_path() {
        return Some(ConfigStoreScopeKind::SyncTasks);
    }

    let exclusion_sets_path = state.config_store.exclusion_sets_file_path();
    if path == exclusion_sets_path.as_path() {
        return Some(ConfigStoreScopeKind::ExclusionSets);
    }

    let save_rule_templates_path = state.config_store.save_rule_templates_file_path();
    if path == save_rule_templates_path.as_path() {
        return Some(ConfigStoreScopeKind::SaveRuleTemplates);
    }

    None
}

async fn apply_config_write_side_effects(
    path: &Path,
    app: tauri::AppHandle,
    state: AppState,
) -> Result<(), String> {
    let Some(scope) = config_store_scope_for_path(path, &state) else {
        return Ok(());
    };

    let _ = apply_canonical_config_to_runtime(app.clone(), state.clone()).await?;

    match scope {
        ConfigStoreScopeKind::Settings => {
            let settings = state
                .config_store
                .load_settings()
                .map_err(config_store_error_to_string)?;
            emit_config_store_changed(&app, &["settings"]);
            sync_control_plane_listener(app, state, settings.mcp_enabled).await?;
        }
        ConfigStoreScopeKind::SyncTasks => {
            emit_config_store_changed(&app, &["syncTasks"]);
        }
        ConfigStoreScopeKind::ExclusionSets => {
            emit_config_store_changed(&app, &["exclusionSets"]);
        }
        ConfigStoreScopeKind::SaveRuleTemplates => {
            emit_config_store_changed(&app, &["saveRuleTemplates"]);
        }
    }

    Ok(())
}

fn validate_repaired_config_store_file(
    scope: ConfigStoreFileScope,
    content: &str,
) -> Result<(), String> {
    match scope {
        ConfigStoreFileScope::Settings => {
            let settings = serde_yaml::from_str::<AppSettings>(content)
                .map_err(|error| format!("Invalid settings.yaml content: {error}"))?;
            validate_settings_record(&settings)
        }
        ConfigStoreFileScope::SyncTasks => {
            let tasks = serde_yaml::from_str::<Vec<SyncTaskRecord>>(content)
                .map_err(|error| format!("Invalid tasks.yaml content: {error}"))?;
            validate_sync_task_records(&tasks)
        }
        ConfigStoreFileScope::ExclusionSets => {
            let sets = serde_yaml::from_str::<Vec<ExclusionSetRecord>>(content)
                .map_err(|error| format!("Invalid exclusion_sets.yaml content: {error}"))?;
            validate_exclusion_sets(&sets).map_err(config_store_error_to_string)
        }
        ConfigStoreFileScope::SaveRuleTemplates => {
            let templates = serde_yaml::from_str::<Vec<SaveRuleTemplateRecord>>(content)
                .map_err(|error| format!("Invalid save_rule_templates.yaml content: {error}"))?;
            validate_save_rule_templates(&templates).map_err(config_store_error_to_string)
        }
    }
}

fn canonicalize_repaired_config_store_file(
    scope: ConfigStoreFileScope,
    content: &str,
) -> Result<String, String> {
    match scope {
        ConfigStoreFileScope::SyncTasks => {
            let tasks = serde_yaml::from_str::<Vec<SyncTaskRecord>>(content)
                .map_err(|error| format!("Invalid tasks.yaml content: {error}"))?;
            let normalized = config_store::normalize_task_records(tasks)
                .map_err(config_store_error_to_string)?;
            serde_yaml::to_string(&normalized)
                .map_err(|error| format!("Failed to serialize tasks.yaml content: {error}"))
        }
        ConfigStoreFileScope::Settings
        | ConfigStoreFileScope::ExclusionSets
        | ConfigStoreFileScope::SaveRuleTemplates => Ok(content.to_string()),
    }
}

pub(crate) fn progress_phase_to_log_category(
    phase: &sync_engine::types::SyncProgressPhase,
) -> Option<LogCategory> {
    match phase {
        sync_engine::types::SyncProgressPhase::Copying => Some(LogCategory::FileCopied),
        _ => None,
    }
}

pub(crate) fn compute_volume_mount_diff(
    previous_mounts: &HashSet<String>,
    current_mounts: &HashSet<String>,
) -> (Vec<String>, Vec<String>) {
    let mut mounted: Vec<String> = current_mounts
        .difference(previous_mounts)
        .cloned()
        .collect();
    let mut unmounted: Vec<String> = previous_mounts
        .difference(current_mounts)
        .cloned()
        .collect();

    mounted.sort();
    unmounted.sort();
    (mounted, unmounted)
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct VolumeEmitDebounceState {
    last_emit_at: Option<Instant>,
    trailing_pending: bool,
}

impl VolumeEmitDebounceState {
    pub(crate) fn new() -> Self {
        Self {
            last_emit_at: None,
            trailing_pending: false,
        }
    }
}

fn volume_emit_window_elapsed(
    last_emit_at: Option<Instant>,
    now: Instant,
    debounce_duration: Duration,
) -> bool {
    last_emit_at
        .map(|last| now.duration_since(last) >= debounce_duration)
        .unwrap_or(true)
}

pub(crate) fn handle_volume_watch_event(
    state: &mut VolumeEmitDebounceState,
    now: Instant,
    debounce_duration: Duration,
) -> bool {
    if volume_emit_window_elapsed(state.last_emit_at, now, debounce_duration) {
        state.last_emit_at = Some(now);
        state.trailing_pending = false;
        true
    } else {
        state.trailing_pending = true;
        false
    }
}

pub(crate) fn handle_volume_watch_tick(
    state: &mut VolumeEmitDebounceState,
    now: Instant,
    debounce_duration: Duration,
) -> bool {
    if !state.trailing_pending {
        return false;
    }

    if volume_emit_window_elapsed(state.last_emit_at, now, debounce_duration) {
        state.last_emit_at = Some(now);
        state.trailing_pending = false;
        true
    } else {
        false
    }
}

fn volume_watch_next_tick_delay(
    state: &VolumeEmitDebounceState,
    now: Instant,
    debounce_duration: Duration,
) -> Option<Duration> {
    if !state.trailing_pending {
        return None;
    }

    let Some(last_emit_at) = state.last_emit_at else {
        return Some(Duration::from_millis(0));
    };

    let elapsed = now.saturating_duration_since(last_emit_at);
    Some(debounce_duration.saturating_sub(elapsed))
}

fn emit_runtime_watch_state(
    app: &tauri::AppHandle,
    task_id: &str,
    watching: bool,
    reason: Option<String>,
) {
    let event = RuntimeWatchStateEvent {
        task_id: task_id.to_string(),
        watching,
        reason,
    };
    let _ = app.emit("runtime-watch-state", &event);
}

fn emit_runtime_sync_state(
    app: &tauri::AppHandle,
    task_id: &str,
    syncing: bool,
    origin: SyncEventOrigin,
    reason: Option<String>,
) {
    let event = RuntimeSyncStateEvent {
        task_id: task_id.to_string(),
        syncing,
        origin,
        reason,
    };
    let _ = app.emit("runtime-sync-state", &event);
}

fn emit_runtime_sync_queue_state(
    app: &tauri::AppHandle,
    task_id: &str,
    queued: bool,
    reason: Option<String>,
) {
    let event = RuntimeSyncQueueStateEvent {
        task_id: task_id.to_string(),
        queued,
        reason,
    };
    let _ = app.emit("runtime-sync-queue-state", &event);
}

fn emit_runtime_dry_run_state(
    app: &tauri::AppHandle,
    task_id: &str,
    dry_running: bool,
    reason: Option<String>,
) {
    let event = RuntimeDryRunStateEvent {
        task_id: task_id.to_string(),
        dry_running,
        reason,
    };
    let _ = app.emit("runtime-dry-run-state", &event);
}

fn emit_dry_run_progress(app: &tauri::AppHandle, event: &DryRunProgressEvent) {
    let _ = app.emit("dry-run-progress", event);
}

fn emit_batch_via_channel_or_event<R: tauri::Runtime, T: serde::Serialize + Clone>(
    app: &tauri::AppHandle<R>,
    event_name: &str,
    batch_channel: Option<&Channel<T>>,
    event: &T,
) {
    if let Some(batch_channel) = batch_channel {
        let _ = batch_channel.send(event.clone());
    } else {
        let _ = app.emit(event_name, event);
    }
}

pub(crate) fn emit_task_log_batch_transport<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    event: &logging::LogBatchEvent,
) {
    let Some(task_id) = event.task_id.as_deref() else {
        let _ = app.emit("new-logs-batch", event);
        return;
    };

    let Some(state) = app.try_state::<AppState>() else {
        let _ = app.emit("new-logs-batch", event);
        return;
    };

    let subscriptions: Vec<(String, Channel<logging::LogBatchEvent>)> = {
        let subscriptions = state.task_log_batch_subscriptions.lock().unwrap();
        subscriptions
            .iter()
            .filter(|(_, subscription)| subscription.task_id == task_id)
            .map(|(subscription_id, subscription)| {
                (subscription_id.clone(), subscription.batch_channel.clone())
            })
            .collect()
    };

    if subscriptions.is_empty() {
        let _ = app.emit("new-logs-batch", event);
        return;
    }

    let mut stale_subscription_ids = Vec::new();
    for (subscription_id, batch_channel) in subscriptions {
        if batch_channel.send(event.clone()).is_err() {
            stale_subscription_ids.push(subscription_id);
        }
    }

    if !stale_subscription_ids.is_empty() {
        let mut subscriptions = state.task_log_batch_subscriptions.lock().unwrap();
        for subscription_id in stale_subscription_ids {
            subscriptions.remove(&subscription_id);
        }
    }
}

fn emit_dry_run_diff_batch<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    diff_batch_channel: Option<&Channel<DryRunDiffBatchEvent>>,
    event: &DryRunDiffBatchEvent,
) {
    emit_batch_via_channel_or_event(app, "dry-run-diff-batch", diff_batch_channel, event);
}

fn emit_sync_progress(app: &tauri::AppHandle, event: &SyncProgressEvent) {
    let _ = app.emit("sync-progress", event);
}

fn emit_sync_file_batch<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    file_batch_channel: Option<&Channel<SyncFileBatchEvent>>,
    event: &SyncFileBatchEvent,
) {
    emit_batch_via_channel_or_event(app, "sync-file-batch", file_batch_channel, event);
}

fn emit_sync_session_finished(app: &tauri::AppHandle, event: &SyncSessionFinishedEvent) {
    let _ = app.emit("sync-session-finished", event);
}

fn dry_run_progress_event(task_id: &str, progress: &DryRunProgress) -> DryRunProgressEvent {
    DryRunProgressEvent {
        task_id: task_id.to_string(),
        phase: progress.phase,
        message: progress.message.clone(),
        current: progress.current,
        total: progress.total,
        processed_bytes: progress.processed_bytes,
        total_bytes: progress.total_bytes,
        summary: progress.summary.clone(),
    }
}

fn sync_progress_event(
    task_id: &str,
    origin: SyncEventOrigin,
    progress: &sync_engine::types::SyncProgress,
) -> SyncProgressEvent {
    SyncProgressEvent {
        task_id: task_id.to_string(),
        origin,
        phase: progress.phase.clone(),
        message: progress
            .current_file
            .clone()
            .unwrap_or_else(|| "Syncing...".to_string()),
        current: progress.processed_files,
        total: progress.total_files,
        processed_bytes: progress.processed_bytes,
        total_bytes: progress.total_bytes,
        current_file_bytes_copied: progress.bytes_copied_current_file,
        current_file_total_bytes: progress.current_file_total_bytes,
    }
}

fn try_update_mcp_progress_from_sync_event(
    jobs: &McpJobRegistry,
    job_id: Option<&str>,
    event: &SyncProgressEvent,
) {
    if let Some(job_id) = job_id {
        jobs.try_update_progress(
            job_id,
            McpJobProgress {
                message: Some(event.message.clone()),
                current: event.current,
                total: event.total,
                processed_bytes: event.processed_bytes,
                total_bytes: event.total_bytes,
                current_file_bytes_copied: event.current_file_bytes_copied,
                current_file_total_bytes: event.current_file_total_bytes,
            },
            unix_now_ms(),
        );
    }
}

struct LiveSyncProgressContext<'a> {
    progress_state: &'a SyncProgressState,
    task_id_for_log: &'a str,
    app_for_log: &'a tauri::AppHandle,
    log_manager: &'a LogManager,
    recurring_history_detail_entries: &'a Arc<StdMutex<Vec<RecurringScheduleHistoryDetailEntry>>>,
    task_id_for_progress: &'a str,
    progress_origin: SyncEventOrigin,
    app_for_progress: &'a tauri::AppHandle,
    mcp_jobs: &'a McpJobRegistry,
    mcp_job_id: Option<&'a str>,
    progress: &'a sync_engine::types::SyncProgress,
}

fn handle_live_sync_progress(context: LiveSyncProgressContext<'_>) {
    let LiveSyncProgressContext {
        progress_state,
        task_id_for_log,
        app_for_log,
        log_manager,
        recurring_history_detail_entries,
        task_id_for_progress,
        progress_origin,
        app_for_progress,
        mcp_jobs,
        mcp_job_id,
        progress,
    } = context;
    if let Some(current) = &progress.current_file {
        if let Some(category) = progress_phase_to_log_category(&progress.phase) {
            if progress_state.should_update_file(&category, current) {
                let now = chrono::Utc::now().to_rfc3339();
                let message = match &category {
                    LogCategory::FileCopied => {
                        let file_size = format_bytes(progress.current_file_total_bytes);
                        format!("Copy: {} ({})", current, file_size)
                    }
                    LogCategory::FileDeleted => format!("Delete: {}", current),
                    _ => current.to_string(),
                };
                let entry = logging::LogEntry {
                    id: now.clone(),
                    timestamp: now,
                    level: "info".to_string(),
                    message,
                    task_id: Some(task_id_for_log.to_string()),
                    category,
                };

                if let Some(batch) = progress_state.add_log(entry) {
                    capture_recurring_schedule_detail_entries(
                        recurring_history_detail_entries,
                        &batch,
                    );
                    log_manager.log_batch_entries(
                        batch,
                        Some(task_id_for_log.to_string()),
                        Some(app_for_log),
                    );
                }
            }
        }
    }

    let should_emit = progress_state.should_emit_progress();
    if should_emit || progress.processed_files == progress.total_files {
        let event = sync_progress_event(task_id_for_progress, progress_origin, progress);
        emit_sync_progress(app_for_progress, &event);
        try_update_mcp_progress_from_sync_event(mcp_jobs, mcp_job_id, &event);
    }
}

fn mcp_progress_from_dry_run(progress: &DryRunProgress) -> McpJobProgress {
    McpJobProgress {
        message: Some(progress.message.clone()),
        current: progress.current,
        total: progress.total,
        processed_bytes: progress.processed_bytes,
        total_bytes: progress.total_bytes,
        current_file_bytes_copied: 0,
        current_file_total_bytes: 0,
    }
}

fn emit_runtime_auto_unmount_request(
    app: &tauri::AppHandle,
    event: RuntimeAutoUnmountRequestEvent,
) {
    let _ = app.emit("runtime-auto-unmount-request", &event);
}

fn emit_close_requested(app: &tauri::AppHandle, source: CloseRequestSource) {
    let event = CloseRequestedEvent { source };
    let _ = app.emit("close-requested", &event);
}

fn unix_now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn system_time_to_unix_ms(value: SystemTime) -> Option<i64> {
    value
        .duration_since(SystemTime::UNIX_EPOCH)
        .ok()
        .map(|duration| duration.as_millis() as i64)
}

fn display_path(path: &Path) -> String {
    path.to_string_lossy().to_string()
}

async fn resolve_existing_canonical_dir(path: &Path, label: &str) -> Result<PathBuf, String> {
    let metadata = tokio::fs::metadata(path)
        .await
        .map_err(|error| format!("Failed to access {label}: {error}"))?;
    if !metadata.is_dir() {
        return Err(format!(
            "{label} is not a directory: {}",
            display_path(path)
        ));
    }

    tokio::fs::canonicalize(path)
        .await
        .map_err(|error| format!("Failed to canonicalize {label}: {error}"))
}

async fn resolve_target_snapshot_root(path: &Path) -> Result<PathBuf, String> {
    match tokio::fs::metadata(path).await {
        Ok(metadata) => {
            if !metadata.is_dir() {
                return Err(format!(
                    "Target path exists but is not a directory: {}",
                    display_path(path)
                ));
            }
            tokio::fs::canonicalize(path)
                .await
                .map_err(|error| format!("Failed to canonicalize target: {error}"))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(path.to_path_buf()),
        Err(error) => Err(format!("Failed to access target: {error}")),
    }
}

async fn capture_dry_run_root_snapshot(
    canonical_source_root: &Path,
    resolved_target_root: &Path,
) -> Result<(DryRunRootSnapshot, DryRunRootSnapshot), String> {
    let source_root = DryRunRootSnapshot::ExistingCanonical(display_path(canonical_source_root));
    let target_root = match tokio::fs::metadata(resolved_target_root).await {
        Ok(metadata) => {
            if !metadata.is_dir() {
                return Err(format!(
                    "Target path exists but is not a directory: {}",
                    display_path(resolved_target_root)
                ));
            }
            let canonical = tokio::fs::canonicalize(resolved_target_root)
                .await
                .map_err(|error| format!("Failed to canonicalize target: {error}"))?;
            DryRunRootSnapshot::ExistingCanonical(display_path(&canonical))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            DryRunRootSnapshot::MissingResolved(display_path(resolved_target_root))
        }
        Err(error) => return Err(format!("Failed to access target: {error}")),
    };

    Ok((source_root, target_root))
}

async fn capture_dry_run_candidate_path_snapshot(
    path: &Path,
) -> Result<DryRunCandidatePathSnapshot, String> {
    match tokio::fs::symlink_metadata(path).await {
        Ok(metadata) => Ok(DryRunCandidatePathSnapshot {
            exists: true,
            size: metadata.is_file().then_some(metadata.len()),
            modified_unix_ms: metadata.modified().ok().and_then(system_time_to_unix_ms),
        }),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Ok(DryRunCandidatePathSnapshot {
                exists: false,
                size: None,
                modified_unix_ms: None,
            })
        }
        Err(error) => Err(format!(
            "Failed to read candidate metadata '{}': {}",
            display_path(path),
            error
        )),
    }
}

async fn clear_dry_run_artifact(task_id: &str, state: &AppState) {
    let mut artifacts = state.dry_run_artifacts.write().await;
    artifacts.remove(task_id);
}

async fn store_dry_run_artifact(task_id: &str, artifact: DryRunArtifact, state: &AppState) {
    let mut artifacts = state.dry_run_artifacts.write().await;
    artifacts.insert(task_id.to_string(), artifact);
}

async fn load_dry_run_artifact(task_id: &str, state: &AppState) -> Option<DryRunArtifact> {
    let artifacts = state.dry_run_artifacts.read().await;
    artifacts.get(task_id).cloned()
}

struct DryRunArtifactContext<'a> {
    raw_source: &'a str,
    raw_target: &'a str,
    source: &'a Path,
    extra_sources: &'a [ExtraSourcePath],
    target: &'a Path,
    checksum_mode: bool,
    exclude_patterns: &'a [String],
    save_rule: Option<&'a SaveRuleTemplateRecord>,
}

async fn build_dry_run_artifact(
    context: DryRunArtifactContext<'_>,
    result: &DryRunResult,
    target_newer_conflicts: &[TargetNewerConflictCandidate],
) -> Result<DryRunArtifact, String> {
    let DryRunArtifactContext {
        raw_source,
        raw_target,
        source,
        extra_sources,
        target,
        checksum_mode,
        exclude_patterns,
        save_rule,
    } = context;
    let canonical_source_root = resolve_existing_canonical_dir(source, "source").await?;
    let target_snapshot_root = resolve_target_snapshot_root(target).await?;
    let (source_root, target_root) =
        capture_dry_run_root_snapshot(&canonical_source_root, target).await?;

    let extra_source_roots = extra_source_root_snapshot(extra_sources).await?;
    let mut seen_paths = HashSet::new();
    let mut candidates = Vec::new();

    for diff in &result.diffs {
        if !seen_paths.insert((diff.source_root.clone(), diff.path.clone())) {
            continue;
        }

        let diff_source_root = diff
            .source_root
            .as_deref()
            .unwrap_or(&canonical_source_root);
        candidates.push(DryRunArtifactCandidate {
            source_root: diff.source_root.clone(),
            relative_path: diff.path.clone(),
            target_relative_path: diff.target_path.clone(),
            source: capture_dry_run_candidate_path_snapshot(&diff_source_root.join(&diff.path))
                .await?,
            target: capture_dry_run_candidate_path_snapshot(
                &target_snapshot_root.join(diff.target_relative_path()),
            )
            .await?,
        });
    }

    for conflict in target_newer_conflicts {
        // 충돌 후보는 소스 절대 경로를 가지므로 그 경로에서 루트를 되짚는다.
        let conflict_source_root = conflict
            .source_path
            .ancestors()
            .nth(conflict.path.components().count())
            .map(Path::to_path_buf)
            .filter(|root| root != &canonical_source_root);
        if !seen_paths.insert((conflict_source_root.clone(), conflict.path.clone())) {
            continue;
        }

        candidates.push(DryRunArtifactCandidate {
            source_root: conflict_source_root,
            relative_path: conflict.path.clone(),
            target_relative_path: conflict.target_relative_path.clone(),
            source: capture_dry_run_candidate_path_snapshot(&conflict.source_path).await?,
            target: capture_dry_run_candidate_path_snapshot(
                &target_snapshot_root.join(
                    conflict
                        .target_relative_path
                        .as_deref()
                        .unwrap_or(&conflict.path),
                ),
            )
            .await?,
        });
    }

    Ok(DryRunArtifact {
        config: DryRunTaskConfigSnapshot {
            source: raw_source.to_string(),
            extra_sources: extra_source_roots,
            target: raw_target.to_string(),
            checksum_mode,
            exclude_patterns: exclude_patterns.to_vec(),
            save_rule: save_rule.cloned(),
        },
        source_root,
        target_root,
        result: result.clone(),
        target_newer_conflicts: target_newer_conflicts.to_vec(),
        candidates,
        copy_history_fingerprint: None,
    })
}

/// 캐시된 Dry Run을 실행하다 건너뛴 파일이나 그 타깃 폴더가 바뀌어 멈췄으면, 오래된 계획 오류로
/// 바꿔 UI가 새 Dry Run을 안내하게 한다 (ADR-0024, ADR-0040).
fn stale_aware_copy_error(err_text: String, from_cached_dry_run: bool) -> String {
    let skip_basis_changed = err_text.contains(sync_engine::engine::SKIPPED_FILE_CHANGED_ERROR)
        || err_text.contains(sync_engine::engine::SKIP_TARGET_CHANGED_ERROR);
    if from_cached_dry_run && skip_basis_changed {
        format!("{DRY_RUN_ARTIFACT_STALE_ERROR} {err_text}")
    } else {
        err_text
    }
}

/// 캐시된 계획과 이번 실행의 복사 기록이 같은지 (ADR-0040).
/// 계획 뒤에 기록을 읽을 수 없게 됐거나, 지워졌거나, 다른 실행이 더했으면 새 Dry Run을 요구한다.
fn ensure_dry_run_artifact_copy_history_matches(
    artifact: &DryRunArtifact,
    copy_history: Option<&CopyHistoryLedger>,
) -> Result<(), String> {
    if artifact.copy_history_fingerprint != copy_history.map(CopyHistoryLedger::fingerprint) {
        return Err(format!(
            "{DRY_RUN_ARTIFACT_STALE_ERROR} Copy history state changed since the Dry Run."
        ));
    }
    Ok(())
}

async fn validate_dry_run_artifact(
    artifact: &DryRunArtifact,
    context: DryRunArtifactContext<'_>,
    cancel_token: Option<&CancellationToken>,
) -> Result<(), String> {
    let DryRunArtifactContext {
        raw_source,
        raw_target,
        source,
        extra_sources,
        target,
        checksum_mode,
        exclude_patterns,
        save_rule,
    } = context;
    if cancel_token.is_some_and(CancellationToken::is_cancelled) {
        return Err(SYNC_CANCELLED_BY_USER_ERROR.to_string());
    }

    let current_config = DryRunTaskConfigSnapshot {
        source: raw_source.to_string(),
        extra_sources: extra_source_root_snapshot(extra_sources).await?,
        target: raw_target.to_string(),
        checksum_mode,
        exclude_patterns: exclude_patterns.to_vec(),
        save_rule: save_rule.cloned(),
    };

    if artifact.config != current_config {
        return Err(DRY_RUN_ARTIFACT_STALE_ERROR.to_string());
    }

    let canonical_source_root = resolve_existing_canonical_dir(source, "source").await?;
    let target_snapshot_root = resolve_target_snapshot_root(target).await?;
    let (source_root, target_root) =
        capture_dry_run_root_snapshot(&canonical_source_root, target).await?;

    if artifact.source_root != source_root || artifact.target_root != target_root {
        return Err(DRY_RUN_ARTIFACT_STALE_ERROR.to_string());
    }

    for candidate in &artifact.candidates {
        if cancel_token.is_some_and(CancellationToken::is_cancelled) {
            return Err(SYNC_CANCELLED_BY_USER_ERROR.to_string());
        }
        let candidate_source_root = candidate
            .source_root
            .as_deref()
            .unwrap_or(&canonical_source_root);
        let current_source = capture_dry_run_candidate_path_snapshot(
            &candidate_source_root.join(&candidate.relative_path),
        )
        .await?;
        let current_target = capture_dry_run_candidate_path_snapshot(
            &target_snapshot_root.join(
                candidate
                    .target_relative_path
                    .as_deref()
                    .unwrap_or(&candidate.relative_path),
            ),
        )
        .await?;

        if current_source != candidate.source || current_target != candidate.target {
            return Err(format!(
                "{DRY_RUN_ARTIFACT_STALE_ERROR} Changed path: {}",
                candidate.relative_path.to_string_lossy()
            ));
        }
    }

    Ok(())
}

fn conflict_file_info_changed(before: &ConflictFileInfo, current: &ConflictFileInfo) -> bool {
    before.size != current.size
        || before.modified_unix_ms != current.modified_unix_ms
        || before.created_unix_ms != current.created_unix_ms
}

fn pending_conflict_count(items: &[TargetNewerConflictItem]) -> usize {
    items
        .iter()
        .filter(|item| item.status == ConflictItemStatus::Pending)
        .count()
}

fn to_conflict_summary(session: &ConflictReviewSession) -> ConflictSessionSummary {
    let pending_count = pending_conflict_count(&session.items);
    let total_count = session.items.len();
    ConflictSessionSummary {
        id: session.id.clone(),
        task_id: session.task_id.clone(),
        task_name: session.task_name.clone(),
        source_root: session.source_root.clone(),
        target_root: session.target_root.clone(),
        origin: session.origin.clone(),
        created_at_unix_ms: session.created_at_unix_ms,
        total_count,
        pending_count,
        resolved_count: total_count.saturating_sub(pending_count),
    }
}

fn to_conflict_detail(session: &ConflictReviewSession) -> ConflictSessionDetail {
    let summary = to_conflict_summary(session);
    ConflictSessionDetail {
        id: summary.id,
        task_id: summary.task_id,
        task_name: summary.task_name,
        source_root: summary.source_root,
        target_root: summary.target_root,
        origin: summary.origin,
        created_at_unix_ms: summary.created_at_unix_ms,
        total_count: summary.total_count,
        pending_count: summary.pending_count,
        resolved_count: summary.resolved_count,
        items: session.items.clone(),
    }
}

async fn list_conflict_session_summaries_internal(state: &AppState) -> Vec<ConflictSessionSummary> {
    let sessions = state.conflict_review_sessions.read().await;
    let mut summaries: Vec<ConflictSessionSummary> =
        sessions.values().map(to_conflict_summary).collect();
    summaries.sort_by(|a, b| b.created_at_unix_ms.cmp(&a.created_at_unix_ms));
    summaries
}

async fn emit_conflict_review_queue_changed<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    state: &AppState,
) {
    let sessions = list_conflict_session_summaries_internal(state).await;
    let _ = app.emit(
        "conflict-review-queue-changed",
        &ConflictReviewQueueChangedEvent { sessions },
    );
}

fn conflict_file_info_from_candidate(
    snapshot: &sync_engine::ConflictFileSnapshot,
) -> ConflictFileInfo {
    ConflictFileInfo {
        size: snapshot.size,
        modified_unix_ms: snapshot.modified_unix_ms,
        created_unix_ms: snapshot.created_unix_ms,
    }
}

fn build_conflict_item(
    index: usize,
    candidate: &TargetNewerConflictCandidate,
) -> TargetNewerConflictItem {
    TargetNewerConflictItem {
        id: format!("item-{:06}", index),
        relative_path: candidate.path.to_string_lossy().to_string(),
        source_path: candidate.source_path.to_string_lossy().to_string(),
        target_path: candidate.target_path.to_string_lossy().to_string(),
        source: conflict_file_info_from_candidate(&candidate.source),
        target: conflict_file_info_from_candidate(&candidate.target),
        status: ConflictItemStatus::Pending,
        note: None,
        resolved_at_unix_ms: None,
    }
}

fn dedupe_conflict_candidates_by_target_path(
    candidates: &[TargetNewerConflictCandidate],
) -> Vec<&TargetNewerConflictCandidate> {
    let mut indexes_by_target = HashMap::new();
    let mut deduped = Vec::new();

    for candidate in candidates {
        let target_key = candidate.target_path.to_string_lossy().to_string();
        if let Some(index) = indexes_by_target.get(&target_key).copied() {
            deduped[index] = candidate;
        } else {
            indexes_by_target.insert(target_key, deduped.len());
            deduped.push(candidate);
        }
    }

    deduped
}

fn next_conflict_item_id(session: &ConflictReviewSession) -> String {
    format!("item-{:06}", session.items.len() + 1)
}

fn merge_pending_conflict_item_into_session(
    session: &mut ConflictReviewSession,
    mut item: TargetNewerConflictItem,
) -> bool {
    if let Some(existing) = session.items.iter_mut().find(|existing| {
        existing.status == ConflictItemStatus::Pending && existing.target_path == item.target_path
    }) {
        item.id = existing.id.clone();
        *existing = item;
        true
    } else {
        item.id = next_conflict_item_id(session);
        session.items.push(item);
        false
    }
}

fn append_resolved_conflict_item_to_session(
    session: &mut ConflictReviewSession,
    mut item: TargetNewerConflictItem,
) {
    item.id = next_conflict_item_id(session);
    session.items.push(item);
}

fn pending_conflict_session_ids_for_task_roots(
    sessions: &HashMap<String, ConflictReviewSession>,
    task_id: &str,
    source_root: &str,
    target_root: &str,
) -> Vec<String> {
    let mut matching_sessions: Vec<(String, i64)> = sessions
        .iter()
        .filter(|(_, session)| {
            session.task_id == task_id
                && session.source_root == source_root
                && session.target_root == target_root
                && pending_conflict_count(&session.items) > 0
        })
        .map(|(session_id, session)| (session_id.clone(), session.created_at_unix_ms))
        .collect();

    matching_sessions
        .sort_by(|left, right| left.1.cmp(&right.1).then_with(|| left.0.cmp(&right.0)));
    matching_sessions
        .into_iter()
        .map(|(session_id, _)| session_id)
        .collect()
}

fn conflict_resolution_success_log_details(
    action: &ConflictResolutionAction,
) -> (&'static str, &'static str) {
    match action {
        ConflictResolutionAction::ForceCopy => ("warning", "force copied source over target"),
        ConflictResolutionAction::RenameThenCopy => {
            ("success", "renamed target then copied source")
        }
        ConflictResolutionAction::Skip => ("warning", "skipped for this run"),
    }
}

fn conflict_resolution_failure_action_text(action: &ConflictResolutionAction) -> &'static str {
    match action {
        ConflictResolutionAction::ForceCopy => "force copy source over target",
        ConflictResolutionAction::RenameThenCopy => "rename target then copy source",
        ConflictResolutionAction::Skip => "skip for this run",
    }
}

fn log_conflict_resolution_success<R: tauri::Runtime>(
    state: &AppState,
    app: Option<&AppHandle<R>>,
    task_id: &str,
    session_id: &str,
    item: &TargetNewerConflictItem,
    action: &ConflictResolutionAction,
    note: Option<&str>,
) {
    let (level, action_text) = conflict_resolution_success_log_details(action);
    let mut message = format!(
        "Conflict review [{}] {}: {}",
        session_id, action_text, item.relative_path
    );
    if let Some(note) = note {
        message.push('\n');
        message.push_str(note);
    }
    state.log_manager.log_with_category_and_event(
        level,
        &message,
        Some(task_id.to_string()),
        LogCategory::Other,
        app,
    );
}

fn log_conflict_resolution_failure<R: tauri::Runtime>(
    state: &AppState,
    app: Option<&AppHandle<R>>,
    task_id: &str,
    session_id: &str,
    item: &TargetNewerConflictItem,
    action: &ConflictResolutionAction,
    error: &str,
) {
    let message = format!(
        "Conflict review [{}] failed to {}: {}\n{}",
        session_id,
        conflict_resolution_failure_action_text(action),
        item.relative_path,
        error
    );
    state.log_manager.log_with_category_and_event(
        "error",
        &message,
        Some(task_id.to_string()),
        LogCategory::Other,
        app,
    );
}

fn log_conflict_skip_on_close<R: tauri::Runtime>(
    state: &AppState,
    app: Option<&AppHandle<R>>,
    task_id: &str,
    session_id: &str,
    item: &TargetNewerConflictItem,
) {
    let message = format!(
        "Conflict review [{}] skipped pending item on close: {}",
        session_id, item.relative_path
    );
    state.log_manager.log_with_category_and_event(
        "warning",
        &message,
        Some(task_id.to_string()),
        LogCategory::Other,
        app,
    );
}

fn session_id_for_task(task_id: &str, seq: u64) -> String {
    let ts = unix_now_ms();
    format!("conflict-{task_id}-{ts}-{seq}")
}

fn random_suffix_token(seed: u64) -> String {
    const ALPHANUM: &[u8; 36] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    let mut value = if seed == 0 { 1 } else { seed };
    let mut out = [b'A'; 3];
    for slot in &mut out {
        let index = (value % 36) as usize;
        *slot = ALPHANUM[index];
        value /= 36;
    }
    String::from_utf8_lossy(&out).to_string()
}

fn safe_copy_timestamp_label(modified_unix_ms: Option<i64>) -> String {
    let dt = modified_unix_ms
        .and_then(chrono::DateTime::<chrono::Utc>::from_timestamp_millis)
        .unwrap_or_else(chrono::Utc::now);
    dt.format("%Y%m%d_%H%M%S").to_string()
}

async fn read_current_conflict_file_info(path: &Path) -> Result<ConflictFileInfo, String> {
    let metadata = tokio::fs::metadata(path)
        .await
        .map_err(|e| format!("Failed to read file metadata '{}': {e}", path.display()))?;

    Ok(ConflictFileInfo {
        size: metadata.len(),
        modified_unix_ms: metadata.modified().ok().and_then(system_time_to_unix_ms),
        created_unix_ms: metadata.created().ok().and_then(system_time_to_unix_ms),
    })
}

async fn reject_symlink_destination_under_root(root: &Path, target: &Path) -> Result<(), String> {
    let relative = target.strip_prefix(root).map_err(|_| {
        format!(
            "Target path '{}' is not under target root '{}'",
            target.display(),
            root.display()
        )
    })?;
    let root_canonical = tokio::fs::canonicalize(root).await.map_err(|error| {
        format!(
            "Failed to canonicalize target root '{}': {error}",
            root.display()
        )
    })?;
    let mut current = root_canonical;

    for component in relative.components() {
        match component {
            Component::Normal(part) => current.push(part),
            Component::CurDir => continue,
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!(
                    "Refusing to write through unsafe target path component: {}",
                    target.display()
                ));
            }
        }

        match tokio::fs::symlink_metadata(&current).await {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(format!(
                    "Refusing to write through symlink target path: {}",
                    current.display()
                ));
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(format!(
                    "Failed to inspect '{}': {error}",
                    current.display()
                ));
            }
        }
    }

    Ok(())
}

async fn copy_file_preserve_under_root(
    source: &Path,
    target_root: &Path,
    target: &Path,
) -> Result<(), String> {
    reject_symlink_destination_under_root(target_root, target).await?;

    if let Some(parent) = target.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|e| format!("Failed to create parent directory: {e}"))?;
    }

    reject_symlink_destination_under_root(target_root, target).await?;

    let mut source_file = tokio::fs::File::open(source)
        .await
        .map_err(|e| format!("Failed to open source file: {e}"))?;
    let mut target_options = tokio::fs::OpenOptions::new();
    target_options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    target_options.custom_flags(nix::fcntl::OFlag::O_NOFOLLOW.bits());
    let mut target_file = target_options
        .open(target)
        .await
        .map_err(|e| format!("Failed to open target file: {e}"))?;
    tokio::io::copy(&mut source_file, &mut target_file)
        .await
        .map_err(|e| format!("Failed to copy file: {e}"))?;

    let meta = tokio::fs::metadata(source)
        .await
        .map_err(|e| format!("Failed to read source metadata: {e}"))?;
    tokio::fs::set_permissions(target, meta.permissions())
        .await
        .map_err(|e| format!("Failed to preserve permissions: {e}"))?;

    if let Ok(modified) = meta.modified() {
        let _ = filetime::set_file_mtime(target, filetime::FileTime::from_system_time(modified));
    }

    Ok(())
}

fn preview_kind_for_path(path: &str) -> &'static str {
    let ext = Path::new(path)
        .extension()
        .and_then(|value| value.to_str())
        .map(|value| value.to_ascii_lowercase());
    let Some(ext) = ext else {
        return "other";
    };

    let image_ext = [
        "png", "jpg", "jpeg", "gif", "bmp", "webp", "tif", "tiff", "heic",
    ];
    let video_ext = ["mp4", "mov", "m4v", "avi", "mkv", "webm"];
    let text_ext = [
        "txt", "md", "json", "yaml", "yml", "toml", "xml", "log", "rs", "ts", "tsx", "js", "jsx",
        "css", "html", "csv", "ini",
    ];
    let document_ext = [
        "pdf", "doc", "docx", "ppt", "pptx", "xls", "xlsx", "pages", "numbers", "key",
    ];

    if image_ext.contains(&ext.as_str()) {
        "image"
    } else if video_ext.contains(&ext.as_str()) {
        "video"
    } else if text_ext.contains(&ext.as_str()) {
        "text"
    } else if document_ext.contains(&ext.as_str()) {
        "document"
    } else {
        "other"
    }
}

fn allow_asset_preview_file(app: &tauri::AppHandle, path: &str) -> Result<(), String> {
    let path = Path::new(path);
    app.asset_protocol_scope()
        .allow_file(path)
        .map_err(|error| {
            format!(
                "Failed to allow preview asset '{}': {error}",
                path.display()
            )
        })?;

    if let Ok(canonical) = path.canonicalize() {
        app.asset_protocol_scope()
            .allow_file(&canonical)
            .map_err(|error| {
                format!(
                    "Failed to allow canonical preview asset '{}': {error}",
                    canonical.display()
                )
            })?;
    }

    Ok(())
}

async fn read_text_preview(path: &str, max_bytes: usize) -> (Option<String>, bool) {
    let Ok(file) = tokio::fs::File::open(path).await else {
        return (None, false);
    };
    let mut reader = tokio::io::BufReader::new(file);
    let mut buffer = vec![0u8; max_bytes.saturating_add(1)];
    let Ok(read_count) = tokio::io::AsyncReadExt::read(&mut reader, &mut buffer).await else {
        return (None, false);
    };
    let truncated = read_count > max_bytes;
    let content = &buffer[..read_count.min(max_bytes)];
    match std::str::from_utf8(content) {
        Ok(text) => (Some(text.to_string()), truncated),
        Err(_) => (None, false),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UuidTokenType {
    Disk,
    Volume,
    SdCard,
    Legacy,
}

struct ParsedUuidSourcePath<'a> {
    token_type: UuidTokenType,
    uuid: &'a str,
    sub_path: &'a str,
}

fn parse_uuid_source_path(path_str: &str) -> Option<ParsedUuidSourcePath<'_>> {
    let token = if path_str.starts_with("[DISK_UUID:") {
        Some(("[DISK_UUID:", UuidTokenType::Disk))
    } else if path_str.starts_with("[VOLUME_UUID:") {
        Some(("[VOLUME_UUID:", UuidTokenType::Volume))
    } else if path_str.starts_with("[SD_CARD_CID:") {
        Some(("[SD_CARD_CID:", UuidTokenType::SdCard))
    } else if path_str.starts_with("[UUID:") {
        Some(("[UUID:", UuidTokenType::Legacy))
    } else {
        None
    }?;

    let (prefix, token_type) = token;
    let end_idx = path_str.find(']')?;

    Some(ParsedUuidSourcePath {
        token_type,
        uuid: &path_str[prefix.len()..end_idx],
        sub_path: &path_str[end_idx + 1..],
    })
}

fn has_uuid_source_prefix(path_str: &str) -> bool {
    path_str.starts_with("[DISK_UUID:")
        || path_str.starts_with("[VOLUME_UUID:")
        || path_str.starts_with("[SD_CARD_CID:")
        || path_str.starts_with("[UUID:")
}

fn uuid_token_label(token_type: UuidTokenType) -> &'static str {
    match token_type {
        UuidTokenType::Disk => "DISK_UUID",
        UuidTokenType::Volume => "VOLUME_UUID",
        UuidTokenType::SdCard => "SD_CARD_CID",
        UuidTokenType::Legacy => "UUID",
    }
}

fn uuid_token_prefix(token_type: UuidTokenType) -> &'static str {
    match token_type {
        UuidTokenType::Disk => "[DISK_UUID:",
        UuidTokenType::Volume => "[VOLUME_UUID:",
        UuidTokenType::SdCard => "[SD_CARD_CID:",
        UuidTokenType::Legacy => "[UUID:",
    }
}

fn normalize_uuid_sub_path(sub_path: &str) -> Result<String, String> {
    let trimmed = sub_path.trim();
    if trimmed.is_empty() {
        return Ok("/".to_string());
    }

    let with_leading = if trimmed.starts_with('/') {
        trimmed.to_string()
    } else {
        format!("/{}", trimmed)
    };

    let mut normalized = with_leading;
    while normalized.contains("//") {
        normalized = normalized.replace("//", "/");
    }
    if normalized.len() > 1 {
        normalized = normalized.trim_end_matches('/').to_string();
    }

    for component in Path::new(&normalized).components() {
        if matches!(component, Component::ParentDir) {
            return Err(
                "UUID source path is invalid or escapes the mounted volume root".to_string(),
            );
        }
    }

    if normalized.is_empty() {
        return Ok("/".to_string());
    }

    Ok(normalized)
}

enum ResolvePathWithUuidOutcome {
    Resolved(PathBuf),
    UuidNotMounted {
        token_type: UuidTokenType,
        uuid: String,
        normalized_source: String,
    },
}

fn resolve_path_with_uuid_outcome(path_str: &str) -> Result<ResolvePathWithUuidOutcome, String> {
    if !has_uuid_source_prefix(path_str) {
        return Ok(ResolvePathWithUuidOutcome::Resolved(PathBuf::from(
            path_str,
        )));
    }

    let parsed = parse_uuid_source_path(path_str)
        .ok_or_else(|| "Invalid UUID source token format".to_string())?;
    if parsed.uuid.trim().is_empty() {
        return Err("Invalid UUID source token format".to_string());
    }

    let normalized_sub_path = normalize_uuid_sub_path(parsed.sub_path)?;
    let normalized_source = format!(
        "{}{}]{}",
        uuid_token_prefix(parsed.token_type),
        parsed.uuid,
        normalized_sub_path
    );

    let monitor = DiskMonitor::new();
    let volumes = monitor.list_volumes().map_err(|e| e.to_string())?;

    let volume = select_volume_for_task(parsed.token_type, parsed.uuid, &volumes).cloned();

    let Some(volume) = volume else {
        return Ok(ResolvePathWithUuidOutcome::UuidNotMounted {
            token_type: parsed.token_type,
            uuid: parsed.uuid.to_string(),
            normalized_source,
        });
    };

    let clean_sub_path = normalized_sub_path.trim_start_matches('/');
    let resolved = volume.mount_point.join(clean_sub_path);
    let mount_root_key = path_key_for_compare(&volume.mount_point);
    let resolved_key = path_key_for_compare(&resolved);
    if !is_same_or_subpath(&mount_root_key, &resolved_key) {
        return Err("UUID source path is invalid or escapes the mounted volume root".to_string());
    }

    Ok(ResolvePathWithUuidOutcome::Resolved(resolved))
}

fn resolve_path_with_uuid(path_str: &str) -> Result<PathBuf, String> {
    match resolve_path_with_uuid_outcome(path_str)? {
        ResolvePathWithUuidOutcome::Resolved(path) => Ok(path),
        ResolvePathWithUuidOutcome::UuidNotMounted {
            token_type, uuid, ..
        } => Err(format!(
            "Volume with {} {} not found (not mounted?)",
            uuid_token_label(token_type),
            uuid
        )),
    }
}

fn ensure_task_requested_path_available(
    task_id: &str,
    requested_path: &Path,
    network_mount: Option<&NetworkMountRecord>,
    role: NetworkMountRole,
    allow_missing_without_mount: bool,
) -> Result<PathBuf, String> {
    let requested_str = requested_path.to_string_lossy();
    if has_uuid_source_prefix(&requested_str) {
        return resolve_path_with_uuid(&requested_str);
    }

    if requested_path.exists() {
        return Ok(requested_path.to_path_buf());
    }

    if let Some(network_mount) = network_mount {
        return network_mount::ensure_mount_available(task_id, role, network_mount, true);
    }

    if allow_missing_without_mount {
        return Ok(requested_path.to_path_buf());
    }

    Err(format!("Path does not exist: {}", requested_path.display()))
}

async fn ensure_task_paths_available(
    task_id: &str,
    requested_source: &Path,
    requested_target: &Path,
    state: &AppState,
) -> Result<(PathBuf, PathBuf), String> {
    let task = match load_sync_task_by_id(task_id, state).await {
        Ok(task) => task,
        Err(error) if error.contains("Sync task not found:") => {
            let source = ensure_task_requested_path_available(
                task_id,
                requested_source,
                None,
                NetworkMountRole::Source,
                false,
            )?;
            let target = ensure_task_requested_path_available(
                task_id,
                requested_target,
                None,
                NetworkMountRole::Target,
                true,
            )?;
            return Ok((source, target));
        }
        Err(error) => return Err(error),
    };
    let source = ensure_task_requested_path_available(
        task_id,
        requested_source,
        task.source_network_mount.as_ref(),
        NetworkMountRole::Source,
        false,
    )?;
    let target = ensure_task_requested_path_available(
        task_id,
        requested_target,
        task.target_network_mount.as_ref(),
        NetworkMountRole::Target,
        true,
    )?;
    Ok((source, target))
}

/// 이번 실행에 쓸 작업 소스들 (ADR-0039).
#[derive(Debug)]
struct TaskRunSources {
    /// 엔진의 기본 소스: 연결된 첫 소스.
    primary: PathBuf,
    /// 기본 소스의 작업 내 순서 (첫 번째 소스 = 0).
    primary_position: usize,
    extras: Vec<ExtraSourcePath>,
    /// 연결되지 않아 건너뛴 소스의 설정 값.
    skipped: Vec<String>,
}

impl TaskRunSources {
    fn single(primary: PathBuf) -> Self {
        Self {
            primary,
            primary_position: 0,
            extras: Vec::new(),
            skipped: Vec::new(),
        }
    }
}

fn source_not_connected_error(source: &str) -> String {
    format!("{SOURCE_NOT_CONNECTED_ERROR} {source}")
}

/// 소스 하나를 지금 경로로 푼다. 연결되지 않았으면 `None`, 형식이 잘못되면 `Err`.
fn resolve_extra_source_path(source: &str) -> Result<Option<PathBuf>, String> {
    input_validation::validate_path_argument(source).map_err(|e| e.to_string())?;
    let path = match resolve_path_with_uuid_outcome(source)? {
        ResolvePathWithUuidOutcome::Resolved(path) => path,
        ResolvePathWithUuidOutcome::UuidNotMounted { .. } => return Ok(None),
    };
    Ok(path.is_dir().then_some(path))
}

/// 여러 소스를 가진 작업의 소스들을 푼다. 어느 소스든 연결되지 않았으면 건너뛰고
/// (`require_all`이면 실패 — 고아 스캔/삭제), 연결된 첫 소스를 기본 소스로 삼는다.
/// 연결된 소스는 대상과도, 서로와도 겹치면 안 된다.
fn resolve_task_run_sources(
    task: &SyncTaskRecord,
    requested_source: &str,
    target: &Path,
    require_all: bool,
) -> Result<TaskRunSources, String> {
    let sources = std::iter::once(requested_source)
        .chain(task.extra_sources.iter().map(|extra| extra.source.as_str()));
    let mut connected: Vec<(usize, PathBuf)> = Vec::new();
    let mut skipped = Vec::new();
    for (position, source) in sources.enumerate() {
        let path = if position == 0 && task.source_network_mount.is_some() {
            Some(ensure_task_requested_path_available(
                &task.id,
                Path::new(source),
                task.source_network_mount.as_ref(),
                NetworkMountRole::Source,
                false,
            )?)
        } else {
            resolve_extra_source_path(source)?
        };
        let Some(path) = path else {
            if require_all {
                return Err(source_not_connected_error(source));
            }
            skipped.push(source.to_string());
            continue;
        };
        ensure_non_overlapping_paths(&path, target)?;
        let key = path_key_for_compare(&path);
        if connected
            .iter()
            .any(|(_, used)| is_path_overlap(&path_key_for_compare(used), &key))
        {
            return Err(format!(
                "Sources of one task must not overlap: {}",
                path.display()
            ));
        }
        connected.push((position, path));
    }

    let mut connected = connected.into_iter();
    let Some((primary_position, primary)) = connected.next() else {
        return Err(source_not_connected_error(requested_source));
    };
    Ok(TaskRunSources {
        primary,
        primary_position,
        extras: connected
            .map(|(position, path)| ExtraSourcePath { position, path })
            .collect(),
        skipped,
    })
}

/// 실행에 쓸 소스들과 대상을 푼다. 추가 소스가 없는 작업은 기존 규칙(기본 소스 필수)을 따른다.
async fn resolve_task_run_paths(
    task_id: &str,
    requested_source: &Path,
    requested_target: &Path,
    require_all: bool,
    state: &AppState,
) -> Result<(TaskRunSources, PathBuf), String> {
    let task = match load_sync_task_by_id(task_id, state).await {
        Ok(task) if !task.extra_sources.is_empty() => task,
        Ok(_) => {
            let (source, target) =
                ensure_task_paths_available(task_id, requested_source, requested_target, state)
                    .await?;
            return Ok((TaskRunSources::single(source), target));
        }
        Err(error) if error.contains("Sync task not found:") => {
            let (source, target) =
                ensure_task_paths_available(task_id, requested_source, requested_target, state)
                    .await?;
            return Ok((TaskRunSources::single(source), target));
        }
        Err(error) => return Err(error),
    };
    let target = ensure_task_requested_path_available(
        task_id,
        requested_target,
        task.target_network_mount.as_ref(),
        NetworkMountRole::Target,
        true,
    )?;
    let sources = resolve_task_run_sources(
        &task,
        &requested_source.to_string_lossy(),
        &target,
        require_all,
    )?;
    Ok((sources, target))
}

fn log_skipped_sources(task_id: &str, sources: &TaskRunSources, state: &AppState) {
    for source in &sources.skipped {
        state.log_manager.log(
            "info",
            &format!("Source not connected, skipped: {source}"),
            Some(task_id.to_string()),
        );
    }
}

/// 드라이런 캐시 비교용: (소스 순서, 정규화된 루트).
async fn extra_source_root_snapshot(
    extra_sources: &[ExtraSourcePath],
) -> Result<Vec<(usize, String)>, String> {
    let mut snapshot = Vec::with_capacity(extra_sources.len());
    for extra in extra_sources {
        let canonical = resolve_existing_canonical_dir(&extra.path, "source").await?;
        snapshot.push((extra.position, display_path(&canonical)));
    }
    Ok(snapshot)
}

#[derive(
    Debug, Clone, serde::Serialize, serde::Deserialize, schemars::JsonSchema, PartialEq, Eq,
)]
#[serde(rename_all = "camelCase")]
struct SyncTaskSourceRecommendation {
    task_id: String,
    task_name: String,
    current_uuid: String,
    current_uuid_type: String,
    proposed_uuid: String,
    proposed_uuid_type: String,
    suggested_source: String,
    proposed_mount_point: PathBuf,
    proposed_volume_name: String,
    confidence_label: String,
    evidence: Vec<String>,
    #[serde(default)]
    evidence_details: Vec<RecommendationEvidence>,
}

/// 추천 근거. `code`는 프론트엔드 i18n 키, `value`는 표시용 값이다.
#[derive(
    Debug, Clone, serde::Serialize, serde::Deserialize, schemars::JsonSchema, PartialEq, Eq,
)]
#[serde(rename_all = "camelCase")]
struct RecommendationEvidence {
    code: String,
    #[serde(default)]
    value: Option<String>,
}

impl RecommendationEvidence {
    fn new(code: &str) -> Self {
        Self {
            code: code.to_string(),
            value: None,
        }
    }

    fn with_value(code: &str, value: impl Into<String>) -> Self {
        Self {
            code: code.to_string(),
            value: Some(value.into()),
        }
    }

    /// 로그·호환용 영어 설명.
    fn describe(&self) -> String {
        let value = self.value.as_deref().unwrap_or("");
        match self.code.as_str() {
            "sdCardCid" => "SD card CID matched".to_string(),
            "deviceSerial" => "device serial matched".to_string(),
            "deviceGuid" => "device GUID matched".to_string(),
            "mediaUuid" => "media UUID matched".to_string(),
            "lastSeenUuid" => "last seen UUID matched".to_string(),
            "capacity" => format!("capacity matched ({value} bytes)"),
            "filesystem" => format!("filesystem matched ({value})"),
            "volumeName" => format!("volume name matched ({value})"),
            "subPath" => "configured source subpath exists".to_string(),
            "transportSerial" => "transport serial matched".to_string(),
            "cameraBodySerial" => format!("camera body serial matched ({value})"),
            "cameraFolderStructure" => "camera folder structure matched".to_string(),
            other => other.to_string(),
        }
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, schemars::JsonSchema, Default)]
#[serde(rename_all = "camelCase")]
struct SyncTaskSourceRecommendationsEnvelope {
    recommendations: Vec<SyncTaskSourceRecommendation>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RecommendationConfidence {
    SdCardCid,
    DeviceSerial,
    DeviceGuid,
    MediaUuid,
    LastSeenUuid,
    Composite,
}

impl RecommendationConfidence {
    fn label(self, evidence: &[RecommendationEvidence]) -> &'static str {
        let has = |code: &str| evidence.iter().any(|item| item.code == code);
        match self {
            // 하드웨어/카메라 단위 근거가 있으면 medium
            RecommendationConfidence::Composite
                if has("transportSerial") || has("cameraBodySerial") =>
            {
                "medium"
            }
            // 볼륨 이름/하위 경로 근거
            RecommendationConfidence::Composite if has("volumeName") || has("subPath") => {
                "fallback"
            }
            // 카메라 폴더 구조만 일치 (같은 기종 카드끼리 구분 불가)
            RecommendationConfidence::Composite => "low",
            RecommendationConfidence::LastSeenUuid => "medium",
            RecommendationConfidence::SdCardCid
            | RecommendationConfidence::DeviceSerial
            | RecommendationConfidence::DeviceGuid
            | RecommendationConfidence::MediaUuid => "high",
        }
    }
}

fn trim_to_option(value: Option<String>) -> Option<String> {
    value.and_then(|raw| {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    })
}

fn task_uuid_descriptor(
    task: &SyncTaskRecord,
) -> Option<(UuidTokenType, config_store::SourceUuidType, String)> {
    if let (Some(uuid), Some(uuid_type)) = (&task.source_uuid, &task.source_uuid_type) {
        let token_type = match uuid_type {
            config_store::SourceUuidType::Disk => UuidTokenType::Disk,
            config_store::SourceUuidType::Volume => UuidTokenType::Volume,
            config_store::SourceUuidType::SdCard => UuidTokenType::SdCard,
        };
        return Some((token_type, uuid_type.clone(), uuid.clone()));
    }

    let parsed = parse_uuid_source_path(&task.source)?;
    let preferred_type = match parsed.token_type {
        UuidTokenType::Disk => config_store::SourceUuidType::Disk,
        UuidTokenType::Volume => config_store::SourceUuidType::Volume,
        UuidTokenType::SdCard => config_store::SourceUuidType::SdCard,
        UuidTokenType::Legacy => config_store::SourceUuidType::Disk,
    };
    Some((parsed.token_type, preferred_type, parsed.uuid.to_string()))
}

fn effective_source_identity(task: &SyncTaskRecord) -> SourceIdentitySnapshot {
    let mut identity = task.source_identity.clone().unwrap_or_default();
    if let Some((token_type, preferred_type, uuid)) = task_uuid_descriptor(task) {
        if identity.last_seen_disk_uuid.is_none()
            && (preferred_type == config_store::SourceUuidType::Disk
                || token_type == UuidTokenType::Disk)
        {
            identity.last_seen_disk_uuid = Some(uuid.clone());
        }
        if identity.last_seen_volume_uuid.is_none()
            && (preferred_type == config_store::SourceUuidType::Volume
                || token_type == UuidTokenType::Volume)
        {
            identity.last_seen_volume_uuid = Some(uuid.clone());
        }
        if identity.sd_card_cid.is_none() && token_type == UuidTokenType::SdCard {
            identity.sd_card_cid = Some(uuid);
        }
    }
    identity
}

fn select_volume_for_task<'a>(
    token_type: UuidTokenType,
    uuid: &str,
    volumes: &'a [system_integration::VolumeInfo],
) -> Option<&'a system_integration::VolumeInfo> {
    match token_type {
        UuidTokenType::Disk => volumes
            .iter()
            .find(|volume| volume.disk_uuid.as_deref() == Some(uuid)),
        UuidTokenType::Volume => volumes
            .iter()
            .find(|volume| volume.volume_uuid.as_deref() == Some(uuid)),
        UuidTokenType::SdCard => volumes
            .iter()
            .find(|volume| volume.sd_card_cid.as_deref() == Some(uuid)),
        UuidTokenType::Legacy => volumes
            .iter()
            .find(|volume| volume.disk_uuid.as_deref() == Some(uuid))
            .or_else(|| {
                volumes
                    .iter()
                    .find(|volume| volume.volume_uuid.as_deref() == Some(uuid))
            }),
    }
}

fn build_source_identity_snapshot(
    task: &SyncTaskRecord,
    volumes: &[system_integration::VolumeInfo],
) -> Option<SourceIdentitySnapshot> {
    let (token_type, _, uuid) = task_uuid_descriptor(task)?;
    let volume = select_volume_for_task(token_type, &uuid, volumes)?;
    Some(SourceIdentitySnapshot {
        device_serial: trim_to_option(volume.device_serial.clone()),
        media_uuid: trim_to_option(volume.media_uuid.clone()),
        device_guid: trim_to_option(volume.device_guid.clone()),
        transport_serial: trim_to_option(volume.transport_serial.clone()),
        bus_protocol: trim_to_option(volume.bus_protocol.clone()),
        filesystem_name: trim_to_option(volume.filesystem_name.clone()),
        total_bytes: volume.total_bytes,
        volume_name: trim_to_option(Some(volume.name.clone())),
        last_seen_disk_uuid: trim_to_option(volume.disk_uuid.clone()),
        last_seen_volume_uuid: trim_to_option(volume.volume_uuid.clone()),
        sd_card_cid: trim_to_option(volume.sd_card_cid.clone()),
        camera_body_serial: camera_identity::read_camera_body_serial(&volume.mount_point),
        camera_folder_signature: camera_identity::read_camera_folder_signature(&volume.mount_point),
    })
}

fn refresh_uuid_source_identity(
    task: &mut SyncTaskRecord,
    volumes: &[system_integration::VolumeInfo],
) {
    if !is_uuid_source(&task.source, task.source_type.clone()) {
        task.source_identity = None;
        return;
    }

    if let Some(mut snapshot) = build_source_identity_snapshot(task, volumes) {
        // 포맷 직후 빈 카드에는 이미지가 없으므로 마지막으로 본 카메라 근거를 유지한다.
        if let Some(previous) = task.source_identity.as_ref() {
            if snapshot.camera_body_serial.is_none() {
                snapshot.camera_body_serial = previous.camera_body_serial.clone();
            }
            if snapshot.camera_folder_signature.is_none() {
                snapshot.camera_folder_signature = previous.camera_folder_signature.clone();
            }
        }
        task.source_identity = Some(snapshot);
    }
}

fn eq_option_case_insensitive(left: &Option<String>, right: &Option<String>) -> bool {
    match (left.as_deref(), right.as_deref()) {
        (Some(left), Some(right)) => left.eq_ignore_ascii_case(right),
        _ => false,
    }
}

fn normalized_uuid_sub_path_for_task(task: &SyncTaskRecord) -> Option<String> {
    task.source_sub_path
        .clone()
        .or_else(|| parse_uuid_source_path(&task.source).map(|parsed| parsed.sub_path.to_string()))
        .and_then(|sub_path| normalize_uuid_sub_path(&sub_path).ok())
}

fn uuid_sub_path_for_task(task: &SyncTaskRecord) -> Option<String> {
    normalized_uuid_sub_path_for_task(task)
        .and_then(|normalized| (normalized != "/").then_some(normalized))
}

fn composite_candidate_matches(
    task: &SyncTaskRecord,
    identity: &SourceIdentitySnapshot,
    volume: &system_integration::VolumeInfo,
) -> Option<Vec<RecommendationEvidence>> {
    let total_bytes = identity.total_bytes?;
    let filesystem_name = identity.filesystem_name.as_ref()?;
    if volume.total_bytes != Some(total_bytes) {
        return None;
    }
    if volume.filesystem_name.as_deref() != Some(filesystem_name.as_str()) {
        return None;
    }

    let sub_path_exists = uuid_sub_path_for_task(task)
        .map(|sub_path| {
            volume
                .mount_point
                .join(sub_path.trim_start_matches('/'))
                .exists()
        })
        .unwrap_or(false);
    let volume_name_matches = identity.volume_name.as_deref() == Some(volume.name.as_str());
    // 카메라 근거는 용량/파일시스템이 맞는 후보에서만, 스냅샷에 값이 있을 때만 읽는다.
    let body_serial_match = trim_to_option(identity.camera_body_serial.clone()).filter(|serial| {
        camera_identity::read_camera_body_serial(&volume.mount_point).as_deref()
            == Some(serial.as_str())
    });
    let folder_signature_matches = identity
        .camera_folder_signature
        .as_deref()
        .and_then(|expected| {
            camera_identity::read_camera_folder_signature(&volume.mount_point)
                .map(|current| camera_identity::camera_folder_signatures_match(expected, &current))
        })
        .unwrap_or(false);

    if !volume_name_matches
        && !sub_path_exists
        && body_serial_match.is_none()
        && !folder_signature_matches
    {
        return None;
    }

    let mut evidence = vec![
        RecommendationEvidence::with_value("capacity", total_bytes.to_string()),
        RecommendationEvidence::with_value("filesystem", filesystem_name.clone()),
    ];
    if volume_name_matches {
        evidence.push(RecommendationEvidence::with_value(
            "volumeName",
            volume.name.clone(),
        ));
    }
    if sub_path_exists {
        evidence.push(RecommendationEvidence::new("subPath"));
    }
    if let Some(serial) = body_serial_match {
        evidence.push(RecommendationEvidence::with_value(
            "cameraBodySerial",
            serial,
        ));
    }
    if folder_signature_matches {
        evidence.push(RecommendationEvidence::new("cameraFolderStructure"));
    }
    if eq_option_case_insensitive(&identity.transport_serial, &volume.transport_serial) {
        evidence.push(RecommendationEvidence::new("transportSerial"));
    }

    Some(evidence)
}

fn select_unique_volume(
    matches: Vec<(&system_integration::VolumeInfo, Vec<RecommendationEvidence>)>,
) -> Option<(&system_integration::VolumeInfo, Vec<RecommendationEvidence>)> {
    if matches.len() == 1 {
        matches.into_iter().next()
    } else {
        None
    }
}

fn resolve_recommended_uuid(
    preferred_type: config_store::SourceUuidType,
    volume: &system_integration::VolumeInfo,
) -> Option<(config_store::SourceUuidType, String)> {
    // 내장 SD 슬롯 카드는 포맷에도 유지되는 CID를 우선 제안한다.
    if let Some(cid) = trim_to_option(volume.sd_card_cid.clone()) {
        return Some((config_store::SourceUuidType::SdCard, cid));
    }
    match preferred_type {
        config_store::SourceUuidType::Disk => volume
            .disk_uuid
            .clone()
            .map(|uuid| (config_store::SourceUuidType::Disk, uuid))
            .or_else(|| {
                volume
                    .volume_uuid
                    .clone()
                    .map(|uuid| (config_store::SourceUuidType::Volume, uuid))
            }),
        config_store::SourceUuidType::Volume | config_store::SourceUuidType::SdCard => volume
            .volume_uuid
            .clone()
            .map(|uuid| (config_store::SourceUuidType::Volume, uuid))
            .or_else(|| {
                volume
                    .disk_uuid
                    .clone()
                    .map(|uuid| (config_store::SourceUuidType::Disk, uuid))
            }),
    }
}

fn build_recommendation(
    task: &SyncTaskRecord,
    volume: &system_integration::VolumeInfo,
    current_token_type: UuidTokenType,
    current_uuid: &str,
    preferred_type: config_store::SourceUuidType,
    confidence: RecommendationConfidence,
    evidence: Vec<RecommendationEvidence>,
) -> Option<SyncTaskSourceRecommendation> {
    let (proposed_uuid_type, proposed_uuid) = resolve_recommended_uuid(preferred_type, volume)?;
    let token_label = match current_token_type {
        UuidTokenType::Disk => "disk",
        UuidTokenType::Volume => "volume",
        UuidTokenType::SdCard => "sdcard",
        UuidTokenType::Legacy => "legacy",
    };
    let (proposed_type_label, proposed_token_type) = match proposed_uuid_type {
        config_store::SourceUuidType::Disk => ("disk", UuidTokenType::Disk),
        config_store::SourceUuidType::Volume => ("volume", UuidTokenType::Volume),
        config_store::SourceUuidType::SdCard => ("sdcard", UuidTokenType::SdCard),
    };
    let suggested_source = format!(
        "{}{}]{}",
        uuid_token_prefix(proposed_token_type),
        proposed_uuid,
        normalized_uuid_sub_path_for_task(task)?
    );

    Some(SyncTaskSourceRecommendation {
        task_id: task.id.clone(),
        task_name: task.name.clone(),
        current_uuid: current_uuid.to_string(),
        current_uuid_type: token_label.to_string(),
        proposed_uuid,
        proposed_uuid_type: proposed_type_label.to_string(),
        suggested_source,
        proposed_mount_point: volume.mount_point.clone(),
        proposed_volume_name: volume.name.clone(),
        confidence_label: confidence.label(&evidence).to_string(),
        evidence: evidence
            .iter()
            .map(RecommendationEvidence::describe)
            .collect(),
        evidence_details: evidence,
    })
}

fn find_task_source_recommendation(
    task: &SyncTaskRecord,
    volumes: &[system_integration::VolumeInfo],
) -> Option<SyncTaskSourceRecommendation> {
    let (current_token_type, preferred_type, current_uuid) = task_uuid_descriptor(task)?;
    if select_volume_for_task(current_token_type, &current_uuid, volumes).is_some() {
        return None;
    }

    let identity = effective_source_identity(task);

    let exact_checks = [
        (
            RecommendationConfidence::SdCardCid,
            identity.sd_card_cid.clone(),
            RecommendationEvidence::new("sdCardCid"),
            Box::new(|volume: &system_integration::VolumeInfo, value: &str| {
                volume.sd_card_cid.as_deref() == Some(value)
            }) as Box<dyn Fn(&system_integration::VolumeInfo, &str) -> bool>,
        ),
        (
            RecommendationConfidence::DeviceSerial,
            identity.device_serial.clone(),
            RecommendationEvidence::new("deviceSerial"),
            Box::new(|volume: &system_integration::VolumeInfo, value: &str| {
                volume.device_serial.as_deref() == Some(value)
            }),
        ),
        (
            RecommendationConfidence::DeviceGuid,
            identity.device_guid.clone(),
            RecommendationEvidence::new("deviceGuid"),
            Box::new(|volume: &system_integration::VolumeInfo, value: &str| {
                volume.device_guid.as_deref() == Some(value)
            }),
        ),
        (
            RecommendationConfidence::MediaUuid,
            identity.media_uuid.clone(),
            RecommendationEvidence::new("mediaUuid"),
            Box::new(|volume: &system_integration::VolumeInfo, value: &str| {
                volume.media_uuid.as_deref() == Some(value)
            }),
        ),
        (
            RecommendationConfidence::LastSeenUuid,
            identity
                .last_seen_disk_uuid
                .clone()
                .or_else(|| identity.last_seen_volume_uuid.clone()),
            RecommendationEvidence::new("lastSeenUuid"),
            Box::new(|volume: &system_integration::VolumeInfo, value: &str| {
                volume.disk_uuid.as_deref() == Some(value)
                    || volume.volume_uuid.as_deref() == Some(value)
            }),
        ),
    ];

    for (confidence, probe, evidence_item, matcher) in exact_checks {
        let Some(probe) = trim_to_option(probe) else {
            continue;
        };
        let matches = volumes
            .iter()
            .filter(|volume| matcher(volume, &probe))
            .map(|volume| (volume, vec![evidence_item.clone()]))
            .collect::<Vec<_>>();
        if let Some((volume, evidence)) = select_unique_volume(matches) {
            return build_recommendation(
                task,
                volume,
                current_token_type,
                &current_uuid,
                preferred_type,
                confidence,
                evidence,
            );
        }
    }

    let composite_matches = volumes
        .iter()
        .filter_map(|volume| {
            composite_candidate_matches(task, &identity, volume).map(|evidence| (volume, evidence))
        })
        .collect::<Vec<_>>();
    let (volume, evidence) = select_unique_volume(composite_matches)?;
    build_recommendation(
        task,
        volume,
        current_token_type,
        &current_uuid,
        preferred_type,
        RecommendationConfidence::Composite,
        evidence,
    )
}

async fn find_sync_task_source_recommendations_internal(
    state: &AppState,
) -> Result<Vec<SyncTaskSourceRecommendation>, String> {
    let tasks = state
        .config_store
        .load_tasks()
        .map_err(config_store_error_to_string)?;
    let volumes = DiskMonitor::new()
        .get_removable_volumes()
        .map_err(|error| format!("Failed to list removable volumes: {error}"))?;

    Ok(tasks
        .iter()
        .filter(|task| is_uuid_source(&task.source, task.source_type.clone()))
        .filter_map(|task| find_task_source_recommendation(task, &volumes))
        .collect())
}

fn resolve_runtime_exclude_patterns(
    task: &RuntimeSyncTask,
    sets: &[RuntimeExclusionSet],
) -> Vec<String> {
    if task.exclusion_sets.is_empty() {
        return Vec::new();
    }

    let selected: HashSet<&str> = task.exclusion_sets.iter().map(String::as_str).collect();
    let mut resolved_patterns = Vec::new();
    let mut seen: HashSet<&str> = HashSet::new();

    for set in sets.iter().filter(|set| selected.contains(set.id.as_str())) {
        for pattern in &set.patterns {
            if seen.insert(pattern.as_str()) {
                resolved_patterns.push(pattern.clone());
            }
        }
    }

    resolved_patterns
}

/// "이미 복사한 미디어 건너뛰기"가 켜진 작업의 복사 기록을 읽는다 (ADR-0040).
/// 기록을 읽을 수 없으면 경고를 남기고 옵션 없이 실행한다 (의심스러우면 복사한다).
/// 기록은 `target`(작업에 설정된 타깃 경로 그대로)에 묶인다. 다른 타깃의 기록은 쓰지 않는다.
/// `target_dir`은 이번 실행이 실제로 복사하는 폴더다 (자동 마운트 경로 등).
fn load_task_copy_history(
    task_id: &str,
    target: &str,
    target_dir: &Path,
    state: &AppState,
) -> Option<Arc<CopyHistoryLedger>> {
    let enabled = match state.config_store.read_tasks() {
        Ok(tasks) => tasks
            .iter()
            .any(|task| task.id == task_id && task.skip_previously_copied),
        Err(error) => {
            state.log_manager.log(
                "warning",
                &format!(
                    "Copy history disabled for this run; failed to load task: {}",
                    error.message()
                ),
                Some(task_id.to_string()),
            );
            return None;
        }
    };
    if !enabled {
        return None;
    }
    match state.copy_history_store.load(task_id, target, target_dir) {
        Ok(ledger) => Some(Arc::new(ledger)),
        Err(error) => {
            state.log_manager.log(
                "warning",
                &format!("Copy history disabled for this run: {error}"),
                Some(task_id.to_string()),
            );
            None
        }
    }
}

/// 타깃이 바뀌면 이전 타깃 기준의 복사 기록을 지운다. 새 타깃이 비어 있어도
/// 예전에 복사한 미디어를 건너뛰지 않게 한다 (ADR-0040).
/// 편집 검증을 모두 마친 뒤, 저장 직전에 부른다. 지우지 못하면 타깃을 바꾸지 않도록 오류를 돌려준다:
/// 남은 기록이 나중에 같은 타깃으로 돌아왔을 때 다시 쓰이면 안 된다.
fn clear_copy_history_if_target_changed(
    task: &SyncTaskRecord,
    previous_target: Option<&str>,
    state: &AppState,
) -> Result<(), String> {
    if previous_target.is_none_or(|previous| previous == task.target) {
        return Ok(());
    }
    state
        .copy_history_store
        .clear(&task.id)
        .map_err(|error| format!("Target not changed: could not reset copy history ({error})"))
}

/// 실행이 끝난 기록을 닫고 저장한다. 그사이 작업이 삭제됐으면 기록을 다시 만들지 않는다.
fn persist_task_copy_history(task_id: &str, ledger: &CopyHistoryLedger, state: &AppState) {
    ledger.close();
    // 작업이 지워졌으면 조용히 저장하지 않고, 작업 목록을 읽지 못하면 저장 실패로 경고한다.
    let task_exists = || {
        state
            .config_store
            .read_tasks()
            .map(|tasks| tasks.iter().any(|task| task.id == task_id))
            .map_err(|error| {
                format!(
                    "could not confirm the task still exists: {}",
                    error.message()
                )
            })
    };
    if let Err(error) = state
        .copy_history_store
        .save_if_dirty_when(task_id, ledger, task_exists)
    {
        state.log_manager.log(
            "warning",
            &format!("Failed to save copy history: {error}"),
            Some(task_id.to_string()),
        );
    }
}

/// 작업에 지정된 저장 규칙 템플릿을 런타임 설정에서 찾는다. 없거나 지워진 ID면 `None`(미러링).
fn resolve_runtime_save_rule(
    task: &RuntimeSyncTask,
    templates: &[SaveRuleTemplateRecord],
) -> Option<SaveRuleTemplateRecord> {
    let id = task.save_rule_id.as_deref()?.trim();
    if id.is_empty() {
        return None;
    }
    templates.iter().find(|template| template.id == id).cloned()
}

/// 프런트엔드가 넘긴 템플릿 ID를 설정 저장소에서 찾는다. 모르는 ID는 오류.
fn resolve_save_rule_by_id(
    save_rule_id: Option<&str>,
    state: &AppState,
) -> Result<Option<SaveRuleTemplateRecord>, String> {
    let Some(id) = save_rule_id.map(str::trim).filter(|id| !id.is_empty()) else {
        return Ok(None);
    };
    input_validation::validate_task_id(id).map_err(|e| e.to_string())?;
    let templates = state
        .config_store
        .load_save_rule_templates()
        .map_err(config_store_error_to_string)?;
    templates
        .into_iter()
        .find(|template| template.id == id)
        .map(Some)
        .ok_or_else(|| format!("Save rule template not found: {id}"))
}

/// 작업이 가리키는 저장 규칙 템플릿이 실제로 존재하는지 확인한다 (MCP·수동 편집 방어).
fn ensure_task_save_rule_exists(task: &SyncTaskRecord, state: &AppState) -> Result<(), String> {
    let Some(id) = task.save_rule_id.as_deref() else {
        return Ok(());
    };
    resolve_save_rule_by_id(Some(id), state).map(|_| ())
}

#[derive(Debug, Clone)]
struct DueRecurringSchedule {
    task: SyncTaskRecord,
    schedule: RecurringScheduleRecord,
    scheduled_for: chrono::DateTime<Utc>,
    dispatch_key: String,
}

fn recurring_schedule_dispatch_key(task_id: &str, schedule_id: &str) -> String {
    format!("{task_id}:{schedule_id}")
}

fn should_capture_recurring_schedule_detail_entry(level: &str, category: &LogCategory) -> bool {
    matches!(
        category,
        LogCategory::FileCopied | LogCategory::FileDeleted | LogCategory::SyncError
    ) || matches!(level, "warning" | "error")
}

fn recurring_schedule_detail_entry_from_log_entry(
    entry: &logging::LogEntry,
) -> Option<RecurringScheduleHistoryDetailEntry> {
    if !should_capture_recurring_schedule_detail_entry(&entry.level, &entry.category) {
        return None;
    }

    Some(RecurringScheduleHistoryDetailEntry {
        timestamp: entry.timestamp.clone(),
        level: entry.level.clone(),
        category: format!("{:?}", entry.category),
        message: entry.message.clone(),
    })
}

fn capture_recurring_schedule_detail_entries(
    detail_buffer: &Arc<StdMutex<Vec<RecurringScheduleHistoryDetailEntry>>>,
    entries: &[logging::LogEntry],
) {
    let captured_entries: Vec<RecurringScheduleHistoryDetailEntry> = entries
        .iter()
        .filter_map(recurring_schedule_detail_entry_from_log_entry)
        .collect();
    if captured_entries.is_empty() {
        return;
    }

    match detail_buffer.lock() {
        Ok(mut buffer) => buffer.extend(captured_entries),
        Err(error) => error.into_inner().extend(captured_entries),
    }
}

fn snapshot_recurring_schedule_detail_entries(
    detail_buffer: &Arc<StdMutex<Vec<RecurringScheduleHistoryDetailEntry>>>,
) -> Vec<RecurringScheduleHistoryDetailEntry> {
    match detail_buffer.lock() {
        Ok(buffer) => buffer.clone(),
        Err(error) => error.into_inner().clone(),
    }
}

fn build_task_log_entry(
    level: &str,
    message: &str,
    task_id: Option<String>,
    category: LogCategory,
) -> logging::LogEntry {
    let now = chrono::Utc::now().to_rfc3339();
    logging::LogEntry {
        id: now.clone(),
        timestamp: now,
        level: level.to_string(),
        message: message.to_string(),
        task_id,
        category,
    }
}

fn emit_task_log_with_recurring_detail<R: tauri::Runtime>(
    log_manager: &LogManager,
    detail_buffer: Option<&Arc<StdMutex<Vec<RecurringScheduleHistoryDetailEntry>>>>,
    level: &str,
    message: &str,
    task_id: Option<String>,
    category: LogCategory,
    app: Option<&tauri::AppHandle<R>>,
) {
    let entry = build_task_log_entry(level, message, task_id.clone(), category);
    if let Some(detail_buffer) = detail_buffer {
        capture_recurring_schedule_detail_entries(detail_buffer, std::slice::from_ref(&entry));
    }
    log_manager.log_batch_entries(vec![entry], task_id, app);
}

fn recurring_schedule_detail_error_entry(
    timestamp: chrono::DateTime<Utc>,
    message: String,
) -> RecurringScheduleHistoryDetailEntry {
    RecurringScheduleHistoryDetailEntry {
        timestamp: timestamp.to_rfc3339(),
        level: "error".to_string(),
        category: "SyncError".to_string(),
        message,
    }
}

fn recurring_schedule_history_summary(execution: &SyncExecutionResult, task_name: &str) -> String {
    if execution.has_pending_conflicts {
        format!(
            "Scheduled sync completed for '{task_name}' with {} conflict(s) pending review.",
            execution.conflict_count
        )
    } else {
        format!(
            "Scheduled sync completed for '{task_name}'. Copied {} file(s).",
            execution.sync_result.files_copied
        )
    }
}

async fn append_recurring_schedule_history_entry(
    task_id: &str,
    schedule: &RecurringScheduleRecord,
    entry: RecurringScheduleHistoryEntry,
    state: &AppState,
) -> Result<(), String> {
    state
        .recurring_schedule_history_store
        .append_entry(task_id, &schedule.id, schedule.retention_count, entry)
        .map(|_| ())
}

async fn run_due_recurring_schedule(
    task: SyncTaskRecord,
    schedule: RecurringScheduleRecord,
    scheduled_for: chrono::DateTime<Utc>,
    app: tauri::AppHandle,
    state: AppState,
) {
    let started_at = Utc::now();
    let exclusion_sets = match state.config_store.load_exclusion_sets() {
        Ok(sets) => sets,
        Err(error) => {
            let finished_at = Utc::now();
            let _ = append_recurring_schedule_history_entry(
                &task.id,
                &schedule,
                RecurringScheduleHistoryEntry {
                    scheduled_for: scheduled_for.to_rfc3339(),
                    started_at: started_at.to_rfc3339(),
                    finished_at: finished_at.to_rfc3339(),
                    status: RecurringScheduleHistoryStatus::Failure,
                    checksum_mode: schedule.checksum_mode,
                    cron_expression: schedule.cron_expression.clone(),
                    timezone: schedule.timezone.clone(),
                    message: "Scheduled sync could not load exclusion sets.".to_string(),
                    error_detail: Some(config_store_error_to_string(error)),
                    conflict_count: 0,
                    detail_entries: vec![recurring_schedule_detail_error_entry(
                        finished_at,
                        "Scheduled sync could not load exclusion sets.".to_string(),
                    )],
                },
                &state,
            )
            .await;
            return;
        }
    };

    let runtime_task = to_runtime_task_record(&task);
    let runtime_sets: Vec<RuntimeExclusionSet> = exclusion_sets
        .iter()
        .map(to_runtime_exclusion_set_record)
        .collect();
    let exclude_patterns = resolve_runtime_exclude_patterns(&runtime_task, &runtime_sets);
    let save_rule = {
        let config = state.runtime_config.read().await;
        resolve_runtime_save_rule(&runtime_task, &config.save_rule_templates)
    };

    let result = execute_sync_internal(SyncExecutionRequest {
        task_id: task.id.clone(),
        task_name: task.name.clone(),
        source: PathBuf::from(task.source.clone()),
        target: PathBuf::from(task.target.clone()),
        checksum_mode: schedule.checksum_mode,
        verify_after_copy: task.verify_after_copy,
        exclude_patterns,
        save_rule,
        app,
        state: state.clone(),
        sync_slot_pre_acquired: false,
        sync_origin: SyncOrigin::Scheduled,
        external_cancel_token: None,
        mcp_job_id: None,
        file_batch_channel: None,
        prepared_dry_run_artifact: None,
    })
    .await;

    let finished_at = Utc::now();
    let history_entry = match result {
        Ok(execution) => RecurringScheduleHistoryEntry {
            scheduled_for: scheduled_for.to_rfc3339(),
            started_at: started_at.to_rfc3339(),
            finished_at: finished_at.to_rfc3339(),
            status: RecurringScheduleHistoryStatus::Success,
            checksum_mode: schedule.checksum_mode,
            cron_expression: schedule.cron_expression.clone(),
            timezone: schedule.timezone.clone(),
            message: recurring_schedule_history_summary(&execution, &task.name),
            error_detail: None,
            conflict_count: execution.conflict_count as u64,
            detail_entries: execution.recurring_history_detail_entries,
        },
        Err(error) => {
            let mut detail_entries = error.recurring_history_detail_entries;
            if detail_entries.is_empty() {
                detail_entries.push(recurring_schedule_detail_error_entry(
                    finished_at,
                    error.error_detail.clone(),
                ));
            }

            RecurringScheduleHistoryEntry {
                scheduled_for: scheduled_for.to_rfc3339(),
                started_at: started_at.to_rfc3339(),
                finished_at: finished_at.to_rfc3339(),
                status: RecurringScheduleHistoryStatus::Failure,
                checksum_mode: schedule.checksum_mode,
                cron_expression: schedule.cron_expression.clone(),
                timezone: schedule.timezone.clone(),
                message: format!("Scheduled sync failed for '{}'.", task.name),
                error_detail: Some(error.error_detail),
                conflict_count: 0,
                detail_entries,
            }
        }
    };

    if let Err(error) =
        append_recurring_schedule_history_entry(&task.id, &schedule, history_entry, &state).await
    {
        eprintln!("[RecurringSchedule] Failed to store history: {error}");
    }
}

fn prune_recurring_dispatch_state(
    tasks: &[SyncTaskRecord],
    last_dispatched: &mut HashMap<String, String>,
) {
    let valid_keys: HashSet<String> = tasks
        .iter()
        .flat_map(|task| {
            task.recurring_schedules
                .iter()
                .map(move |schedule| recurring_schedule_dispatch_key(&task.id, &schedule.id))
        })
        .collect();
    last_dispatched.retain(|key, _| valid_keys.contains(key));
}

fn compute_due_recurring_schedules(
    tasks: &[SyncTaskRecord],
    now: chrono::DateTime<Utc>,
    last_dispatched: &HashMap<String, String>,
) -> Result<(Vec<DueRecurringSchedule>, Option<chrono::DateTime<Utc>>), String> {
    let mut due = Vec::new();
    let mut next_fire: Option<chrono::DateTime<Utc>> = None;

    for task in tasks {
        for schedule in task
            .recurring_schedules
            .iter()
            .filter(|schedule| schedule.enabled)
        {
            let fire_at = match next_scheduled_fire_at(schedule, now)? {
                Some(fire_at) => fire_at,
                None => continue,
            };

            if next_fire.map(|current| fire_at < current).unwrap_or(true) {
                next_fire = Some(fire_at);
            }

            if fire_at > now {
                continue;
            }

            let dispatch_key = recurring_schedule_dispatch_key(&task.id, &schedule.id);
            let dispatch_marker = fire_at.to_rfc3339();
            if last_dispatched.get(&dispatch_key) == Some(&dispatch_marker) {
                continue;
            }

            due.push(DueRecurringSchedule {
                task: task.clone(),
                schedule: schedule.clone(),
                scheduled_for: fire_at,
                dispatch_key,
            });
        }
    }

    Ok((due, next_fire))
}

async fn recurring_scheduler_loop(app: tauri::AppHandle, state: AppState) {
    let mut last_dispatched: HashMap<String, String> = HashMap::new();

    loop {
        let now = Utc::now();
        let tasks = match state.config_store.load_tasks() {
            Ok(tasks) => tasks,
            Err(error) => {
                eprintln!(
                    "[RecurringSchedule] Failed to load tasks: {}",
                    config_store_error_to_string(error)
                );
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs(30)) => {},
                    _ = state.recurring_scheduler_wakeup.notified() => {},
                }
                continue;
            }
        };

        prune_recurring_dispatch_state(&tasks, &mut last_dispatched);

        let (due_schedules, next_fire) =
            match compute_due_recurring_schedules(&tasks, now, &last_dispatched) {
                Ok(result) => result,
                Err(error) => {
                    eprintln!("[RecurringSchedule] Failed to compute schedule: {error}");
                    tokio::select! {
                        _ = tokio::time::sleep(Duration::from_secs(30)) => {},
                        _ = state.recurring_scheduler_wakeup.notified() => {},
                    }
                    continue;
                }
            };

        if !due_schedules.is_empty() {
            for due in due_schedules {
                last_dispatched.insert(due.dispatch_key, due.scheduled_for.to_rfc3339());
                let app_for_task = app.clone();
                let state_for_task = state.clone();
                tauri::async_runtime::spawn(async move {
                    run_due_recurring_schedule(
                        due.task,
                        due.schedule,
                        due.scheduled_for,
                        app_for_task,
                        state_for_task,
                    )
                    .await;
                });
            }
            continue;
        }

        if let Some(next_fire) = next_fire {
            let wait_duration = (next_fire - now)
                .to_std()
                .unwrap_or_else(|_| std::time::Duration::from_secs(0));
            tokio::select! {
                _ = tokio::time::sleep(wait_duration) => {},
                _ = state.recurring_scheduler_wakeup.notified() => {},
            }
        } else {
            state.recurring_scheduler_wakeup.notified().await;
        }
    }
}

fn normalize_path_components(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            _ => normalized.push(component.as_os_str()),
        }
    }
    normalized
}

fn path_key_for_compare(path: &Path) -> String {
    let normalized = normalize_path_components(path);
    let mut key = normalized.to_string_lossy().replace('\\', "/");
    while key.ends_with('/') && key.len() > 1 {
        key.pop();
    }
    key.to_lowercase()
}

fn is_same_or_subpath(parent: &str, child: &str) -> bool {
    if parent == child {
        return true;
    }
    child
        .strip_prefix(parent)
        .map(|rest| rest.starts_with('/'))
        .unwrap_or(false)
}

fn is_path_overlap(a: &str, b: &str) -> bool {
    is_same_or_subpath(a, b) || is_same_or_subpath(b, a)
}

fn ensure_non_overlapping_paths(source: &Path, target: &Path) -> Result<(), String> {
    let source_key = path_key_for_compare(source);
    let target_key = path_key_for_compare(target);

    if is_path_overlap(&source_key, &target_key) {
        return Err(format!(
            "Source and target paths overlap and are not allowed. source='{}', target='{}'",
            source.display(),
            target.display()
        ));
    }

    Ok(())
}

fn mounted_volume_root(path: &Path) -> Option<PathBuf> {
    let mut components = path.components();

    match components.next()? {
        Component::RootDir => {}
        _ => return None,
    }

    match components.next()? {
        Component::Normal(segment) if segment.to_string_lossy().eq_ignore_ascii_case("Volumes") => {
        }
        _ => return None,
    }

    match components.next()? {
        Component::Normal(volume_name) => {
            let mut root = PathBuf::from("/Volumes");
            root.push(volume_name);
            Some(root)
        }
        _ => None,
    }
}

fn mounted_volume_roots() -> Result<HashSet<String>, String> {
    DiskMonitor::new()
        .list_volumes()
        .map(|volumes| {
            volumes
                .into_iter()
                .map(|volume| path_key_for_compare(&volume.mount_point))
                .collect()
        })
        .map_err(|error| format!("Failed to list mounted volumes: {error}"))
}

pub(crate) fn classify_missing_target_path(
    target: &Path,
    mounted_roots: &HashSet<String>,
) -> Result<TargetPreflightKind, String> {
    if let Some(volume_root) = mounted_volume_root(target) {
        let volume_key = path_key_for_compare(&volume_root);
        if !mounted_roots.contains(&volume_key) {
            return Err(format!(
                "Target volume is not mounted: {}",
                volume_root.display()
            ));
        }
    }

    Ok(TargetPreflightKind::WillCreateDirectory)
}

pub(crate) async fn preflight_target_path(
    target: &Path,
    create_missing: bool,
) -> Result<TargetPreflightInfo, String> {
    match tokio::fs::metadata(target).await {
        Ok(metadata) => {
            if !metadata.is_dir() {
                return Err(format!(
                    "Target path exists but is not a directory: {}",
                    target.display()
                ));
            }

            return Ok(TargetPreflightInfo {
                kind: TargetPreflightKind::Ready,
                path: target.display().to_string(),
            });
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(format!(
                "Failed to access target path '{}': {}",
                target.display(),
                error
            ));
        }
    }

    if mounted_volume_root(target).is_some() {
        let mounted_roots = mounted_volume_roots()?;
        classify_missing_target_path(target, &mounted_roots)?;
    }

    if create_missing {
        tokio::fs::create_dir_all(target).await.map_err(|error| {
            format!(
                "Failed to create target directory '{}': {error}",
                target.display()
            )
        })?;

        Ok(TargetPreflightInfo {
            kind: TargetPreflightKind::CreatedDirectory,
            path: target.display().to_string(),
        })
    } else {
        Ok(TargetPreflightInfo {
            kind: TargetPreflightKind::WillCreateDirectory,
            path: target.display().to_string(),
        })
    }
}

fn resolved_path_key(path: &str) -> Result<String, String> {
    match resolve_path_with_uuid_outcome(path)? {
        ResolvePathWithUuidOutcome::Resolved(path) => Ok(path_key_for_compare(&path)),
        ResolvePathWithUuidOutcome::UuidNotMounted {
            normalized_source, ..
        } => Ok(path_key_for_compare(&PathBuf::from(normalized_source))),
    }
}

impl RuntimeTaskValidationIssue {
    fn invalid_input(task: Option<&RuntimeSyncTask>) -> Self {
        Self {
            code: RuntimeTaskValidationCode::InvalidInput,
            task_id: task.map(|item| item.id.clone()),
            task_name: task.map(|item| item.name.clone()),
            conflicting_task_ids: Vec::new(),
            conflicting_task_names: Vec::new(),
            source: task.map(|item| item.source.clone()),
            target: task.map(|item| item.target.clone()),
        }
    }
}

fn runtime_validation_issue_task_ids(issue: &RuntimeTaskValidationIssue) -> Vec<String> {
    let mut task_ids = Vec::new();
    if let Some(task_id) = &issue.task_id {
        task_ids.push(task_id.clone());
    }
    task_ids.extend(issue.conflicting_task_ids.iter().cloned());
    task_ids.sort();
    task_ids.dedup();
    task_ids
}

fn runtime_validation_issue_display_names(issue: &RuntimeTaskValidationIssue) -> Vec<String> {
    let mut names = Vec::new();

    if let Some(task_name) = issue.task_name.as_ref().filter(|name| !name.is_empty()) {
        names.push(task_name.clone());
    } else if let Some(task_id) = &issue.task_id {
        names.push(task_id.clone());
    }

    let related_count = issue
        .conflicting_task_ids
        .len()
        .max(issue.conflicting_task_names.len());

    for index in 0..related_count {
        if let Some(task_name) = issue
            .conflicting_task_names
            .get(index)
            .filter(|name| !name.is_empty())
        {
            names.push(task_name.clone());
        } else if let Some(task_id) = issue.conflicting_task_ids.get(index) {
            names.push(task_id.clone());
        }
    }

    names
}

fn runtime_validation_issue_log_message(issue: &RuntimeTaskValidationIssue) -> String {
    match issue.code {
        RuntimeTaskValidationCode::SourceTargetOverlap => format!(
            "Validation blocked saving sync task '{}' because source and target overlap.",
            issue
                .task_name
                .as_deref()
                .unwrap_or(issue.task_id.as_deref().unwrap_or("unknown"))
        ),
        RuntimeTaskValidationCode::SourceSourceOverlap => format!(
            "Validation blocked saving sync task '{}' because two of its sources overlap.",
            issue
                .task_name
                .as_deref()
                .unwrap_or(issue.task_id.as_deref().unwrap_or("unknown"))
        ),
        RuntimeTaskValidationCode::DuplicateTarget => format!(
            "Validation blocked saving sync tasks '{}' and '{}' because target paths conflict.",
            issue
                .task_name
                .as_deref()
                .unwrap_or(issue.task_id.as_deref().unwrap_or("unknown")),
            issue
                .conflicting_task_names
                .first()
                .map(String::as_str)
                .or_else(|| issue.conflicting_task_ids.first().map(String::as_str))
                .unwrap_or("unknown"),
        ),
        RuntimeTaskValidationCode::TargetSubdirConflict => format!(
            "Validation blocked saving sync tasks '{}' and '{}' because target paths cannot be parent/child.",
            issue
                .task_name
                .as_deref()
                .unwrap_or(issue.task_id.as_deref().unwrap_or("unknown")),
            issue
                .conflicting_task_names
                .first()
                .map(String::as_str)
                .or_else(|| issue.conflicting_task_ids.first().map(String::as_str))
                .unwrap_or("unknown"),
        ),
        RuntimeTaskValidationCode::WatchCycle => {
            let cycle_names = runtime_validation_issue_display_names(issue);
            format!(
                "Validation blocked saving watch tasks because a cycle was detected: {}.",
                cycle_names
                    .iter()
                    .map(|name| format!("'{name}'"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        }
        RuntimeTaskValidationCode::InvalidInput => format!(
            "Validation blocked saving sync task '{}' because its configuration is invalid.",
            issue
                .task_name
                .as_deref()
                .unwrap_or(issue.task_id.as_deref().unwrap_or("unknown"))
        ),
    }
}

fn record_runtime_validation_issue(
    issue: &RuntimeTaskValidationIssue,
    app: Option<&tauri::AppHandle>,
    state: &AppState,
) {
    let message = runtime_validation_issue_log_message(issue);
    state.log_manager.log_with_category_and_event(
        "error",
        &message,
        None,
        LogCategory::ValidationError,
        app,
    );

    for task_id in runtime_validation_issue_task_ids(issue) {
        state.log_manager.log_with_category_and_event(
            "error",
            &message,
            Some(task_id),
            LogCategory::ValidationError,
            app,
        );
    }
}

/// 기본 소스 다음에 추가 소스들.
fn runtime_task_sources(task: &RuntimeSyncTask) -> impl Iterator<Item = &String> {
    std::iter::once(&task.source).chain(task.extra_sources.iter())
}

fn find_runtime_task_validation_issue(
    tasks: &[RuntimeSyncTask],
) -> Option<RuntimeTaskValidationIssue> {
    let mut validated_tasks: Vec<ValidatedRuntimeTask> = Vec::with_capacity(tasks.len());

    for task in tasks {
        if input_validation::validate_task_id(&task.id).is_err()
            || input_validation::validate_path_argument(&task.target).is_err()
            || runtime_task_sources(task)
                .any(|source| input_validation::validate_path_argument(source).is_err())
        {
            return Some(RuntimeTaskValidationIssue::invalid_input(Some(task)));
        }

        let target_key = match resolved_path_key(&task.target) {
            Ok(value) => value,
            Err(_) => return Some(RuntimeTaskValidationIssue::invalid_input(Some(task))),
        };
        let mut source_keys: Vec<String> = Vec::new();
        for source in runtime_task_sources(task) {
            let source_key = match resolved_path_key(source) {
                Ok(value) => value,
                Err(_) => return Some(RuntimeTaskValidationIssue::invalid_input(Some(task))),
            };
            let overlap_code = if is_path_overlap(&source_key, &target_key) {
                Some(RuntimeTaskValidationCode::SourceTargetOverlap)
            } else if source_keys
                .iter()
                .any(|existing| is_path_overlap(existing, &source_key))
            {
                Some(RuntimeTaskValidationCode::SourceSourceOverlap)
            } else {
                None
            };
            if let Some(code) = overlap_code {
                return Some(RuntimeTaskValidationIssue {
                    code,
                    task_id: Some(task.id.clone()),
                    task_name: Some(task.name.clone()),
                    conflicting_task_ids: Vec::new(),
                    conflicting_task_names: Vec::new(),
                    source: Some(source.clone()),
                    target: Some(task.target.clone()),
                });
            }
            source_keys.push(source_key);
        }

        validated_tasks.push(ValidatedRuntimeTask {
            id: task.id.clone(),
            name: task.name.clone(),
            source_keys,
            target_key,
            watch_mode: task.watch_mode,
        });
    }

    for left_index in 0..validated_tasks.len() {
        for right_index in (left_index + 1)..validated_tasks.len() {
            let left = &validated_tasks[left_index];
            let right = &validated_tasks[right_index];

            if is_path_overlap(&left.target_key, &right.target_key) {
                let code = if left.target_key == right.target_key {
                    RuntimeTaskValidationCode::DuplicateTarget
                } else {
                    RuntimeTaskValidationCode::TargetSubdirConflict
                };

                return Some(RuntimeTaskValidationIssue {
                    code,
                    task_id: Some(left.id.clone()),
                    task_name: Some(left.name.clone()),
                    conflicting_task_ids: vec![right.id.clone()],
                    conflicting_task_names: vec![right.name.clone()],
                    source: None,
                    target: Some(tasks[left_index].target.clone()),
                });
            }
        }
    }

    if let Some(cycle) = find_runtime_watch_cycle(&validated_tasks) {
        let mut ordered_cycle_ids: Vec<String> = Vec::new();
        for task_id in cycle {
            if ordered_cycle_ids
                .iter()
                .any(|existing| existing == &task_id)
            {
                continue;
            }
            ordered_cycle_ids.push(task_id);
        }

        let names_by_id: HashMap<&str, &str> = validated_tasks
            .iter()
            .map(|task| (task.id.as_str(), task.name.as_str()))
            .collect();
        let cycle_names: Vec<String> = ordered_cycle_ids
            .iter()
            .map(|task_id| {
                names_by_id
                    .get(task_id.as_str())
                    .copied()
                    .unwrap_or(task_id.as_str())
                    .to_string()
            })
            .collect();

        return Some(RuntimeTaskValidationIssue {
            code: RuntimeTaskValidationCode::WatchCycle,
            task_id: ordered_cycle_ids.first().cloned(),
            task_name: cycle_names.first().cloned(),
            conflicting_task_ids: ordered_cycle_ids.iter().skip(1).cloned().collect(),
            conflicting_task_names: cycle_names.iter().skip(1).cloned().collect(),
            source: None,
            target: None,
        });
    }

    None
}

fn find_runtime_orphan_target_conflict_issue(
    task_id: &str,
    tasks: &[RuntimeSyncTask],
) -> Result<Option<RuntimeTaskValidationIssue>, String> {
    input_validation::validate_task_id(task_id).map_err(|e| e.to_string())?;

    let selected_task = tasks
        .iter()
        .find(|task| task.id == task_id)
        .ok_or_else(|| format!("Sync task not found: {task_id}"))?;

    if input_validation::validate_path_argument(&selected_task.target).is_err() {
        return Ok(Some(RuntimeTaskValidationIssue::invalid_input(Some(
            selected_task,
        ))));
    }

    let selected_target_key = match resolved_path_key(&selected_task.target) {
        Ok(value) => value,
        Err(_) => {
            return Ok(Some(RuntimeTaskValidationIssue::invalid_input(Some(
                selected_task,
            ))))
        }
    };

    for other_task in tasks.iter().filter(|task| task.id != task_id) {
        if input_validation::validate_path_argument(&other_task.target).is_err() {
            continue;
        }

        let Ok(other_target_key) = resolved_path_key(&other_task.target) else {
            continue;
        };

        if is_path_overlap(&selected_target_key, &other_target_key) {
            let code = if selected_target_key == other_target_key {
                RuntimeTaskValidationCode::DuplicateTarget
            } else {
                RuntimeTaskValidationCode::TargetSubdirConflict
            };

            return Ok(Some(RuntimeTaskValidationIssue {
                code,
                task_id: Some(selected_task.id.clone()),
                task_name: Some(selected_task.name.clone()),
                conflicting_task_ids: vec![other_task.id.clone()],
                conflicting_task_names: vec![other_task.name.clone()],
                source: None,
                target: Some(selected_task.target.clone()),
            }));
        }
    }

    Ok(None)
}

fn build_validated_runtime_tasks(
    tasks: &[RuntimeSyncTask],
) -> Result<Vec<ValidatedRuntimeTask>, String> {
    let mut validated_tasks: Vec<ValidatedRuntimeTask> = Vec::with_capacity(tasks.len());

    for task in tasks {
        input_validation::validate_task_id(&task.id).map_err(|e| e.to_string())?;
        input_validation::validate_path_argument(&task.target).map_err(|e| e.to_string())?;
        let target_key = resolved_path_key(&task.target)?;

        let mut source_keys: Vec<String> = Vec::new();
        for source in runtime_task_sources(task) {
            input_validation::validate_path_argument(source).map_err(|e| e.to_string())?;
            let source_key = resolved_path_key(source)?;

            if is_path_overlap(&source_key, &target_key) {
                return Err(format!(
                    "Task '{}' has overlapping source/target paths. source='{}', target='{}'",
                    task.name, source, task.target
                ));
            }
            if source_keys
                .iter()
                .any(|existing| is_path_overlap(existing, &source_key))
            {
                return Err(format!(
                    "Task '{}' has overlapping sources. source='{}'",
                    task.name, source
                ));
            }
            source_keys.push(source_key);
        }

        validated_tasks.push(ValidatedRuntimeTask {
            id: task.id.clone(),
            name: task.name.clone(),
            source_keys,
            target_key,
            watch_mode: task.watch_mode,
        });
    }

    Ok(validated_tasks)
}

fn build_runtime_watch_upstreams(
    validated_tasks: &[ValidatedRuntimeTask],
) -> HashMap<String, HashSet<String>> {
    let mut upstreams: HashMap<String, HashSet<String>> = HashMap::new();

    for downstream in validated_tasks.iter().filter(|task| task.watch_mode) {
        let entry = upstreams.entry(downstream.id.clone()).or_default();
        for upstream in validated_tasks.iter().filter(|task| task.watch_mode) {
            if upstream.id == downstream.id {
                continue;
            }

            if downstream
                .source_keys
                .iter()
                .any(|source_key| is_path_overlap(&upstream.target_key, source_key))
            {
                entry.insert(upstream.id.clone());
            }
        }
    }

    upstreams
}

fn find_runtime_watch_cycle(validated_tasks: &[ValidatedRuntimeTask]) -> Option<Vec<String>> {
    fn visit(
        task_id: &str,
        upstreams: &HashMap<String, HashSet<String>>,
        visiting: &mut Vec<String>,
        visited: &mut HashSet<String>,
    ) -> Option<Vec<String>> {
        if let Some(index) = visiting.iter().position(|candidate| candidate == task_id) {
            let mut cycle = visiting[index..].to_vec();
            cycle.push(task_id.to_string());
            return Some(cycle);
        }

        if !visited.insert(task_id.to_string()) {
            return None;
        }

        visiting.push(task_id.to_string());

        if let Some(task_upstreams) = upstreams.get(task_id) {
            for upstream_id in task_upstreams {
                if let Some(cycle) = visit(upstream_id, upstreams, visiting, visited) {
                    return Some(cycle);
                }
            }
        }

        visiting.pop();
        None
    }

    let upstreams = build_runtime_watch_upstreams(validated_tasks);
    let mut visited: HashSet<String> = HashSet::new();
    let mut visiting: Vec<String> = Vec::new();

    for task in validated_tasks.iter().filter(|task| task.watch_mode) {
        if let Some(cycle) = visit(&task.id, &upstreams, &mut visiting, &mut visited) {
            return Some(cycle);
        }
    }

    None
}

fn validate_runtime_tasks(tasks: &[RuntimeSyncTask]) -> Result<(), String> {
    let validated_tasks = build_validated_runtime_tasks(tasks)?;

    for left_index in 0..validated_tasks.len() {
        for right_index in (left_index + 1)..validated_tasks.len() {
            let left = &validated_tasks[left_index];
            let right = &validated_tasks[right_index];

            if is_path_overlap(&left.target_key, &right.target_key) {
                return Err(format!(
                    "Target path conflict: '{}' and '{}' use overlapping targets.",
                    left.name, right.name
                ));
            }
        }
    }

    if let Some(cycle) = find_runtime_watch_cycle(&validated_tasks) {
        let cycle_names = cycle
            .iter()
            .map(|task_id| {
                validated_tasks
                    .iter()
                    .find(|task| &task.id == task_id)
                    .map(|task| task.name.as_str())
                    .unwrap_or(task_id.as_str())
                    .to_string()
            })
            .collect::<Vec<_>>()
            .join(" -> ");
        return Err(format!("Watch cycle detected: {cycle_names}"));
    }

    Ok(())
}

fn runtime_desired_watch_sources(tasks: &[RuntimeSyncTask]) -> HashMap<String, String> {
    tasks
        .iter()
        .filter(|task| task.watch_mode)
        .map(|task| (task.id.clone(), task.source.clone()))
        .collect()
}

fn runtime_watch_bootstrap_task_ids(tasks: &[RuntimeSyncTask]) -> Vec<String> {
    tasks
        .iter()
        .filter(|task| task.watch_mode)
        .map(|task| task.id.clone())
        .collect()
}

fn runtime_watch_task_needs_restart(
    task_id: &str,
    source: &str,
    managed_sources: &HashMap<String, String>,
    watching_now: &HashSet<String>,
    watching_source_paths: &HashMap<String, String>,
) -> bool {
    let source_changed = managed_sources
        .get(task_id)
        .map(|existing| existing != source)
        .unwrap_or(false);
    let is_managed = managed_sources.contains_key(task_id);
    let is_watching = watching_now.contains(task_id);
    let stale_uuid_watch_registration = has_uuid_source_prefix(source)
        && watching_source_paths
            .get(task_id)
            .is_some_and(|path| !Path::new(path).exists());

    !is_managed || !is_watching || source_changed || stale_uuid_watch_registration
}

fn runtime_watch_restart_task_ids(
    desired_sources: &HashMap<String, String>,
    managed_sources: &HashMap<String, String>,
    watching_now: &HashSet<String>,
    watching_source_paths: &HashMap<String, String>,
) -> Vec<String> {
    let mut task_ids = desired_sources
        .iter()
        .filter_map(|(task_id, source)| {
            runtime_watch_task_needs_restart(
                task_id,
                source,
                managed_sources,
                watching_now,
                watching_source_paths,
            )
            .then_some(task_id.clone())
        })
        .collect::<Vec<_>>();
    task_ids.sort();
    task_ids
}

fn runtime_find_watch_task<'a>(
    tasks: &'a [RuntimeSyncTask],
    task_id: &str,
) -> Option<&'a RuntimeSyncTask> {
    tasks
        .iter()
        .find(|task| task.id == task_id && task.watch_mode)
}

async fn is_runtime_watch_task_active(task_id: &str, state: &AppState) -> bool {
    let managed = {
        let sources = state.runtime_watch_sources.read().await;
        sources.contains_key(task_id)
    };

    if !managed {
        return false;
    }

    let manager = state.watcher_manager.read().await;
    manager.get_watching_tasks().iter().any(|id| id == task_id)
}

async fn acquire_sync_slot(task_id: &str, state: &AppState) -> bool {
    let inserted = state
        .syncing_tasks
        .write()
        .await
        .insert(task_id.to_string());
    if inserted {
        state.tray_activity_wakeup.notify_one();
    }
    inserted
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RuntimeSyncAcquireResult {
    Acquired,
    AlreadySyncing,
    CapacityReached,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RuntimeSyncEnqueueResult {
    Enqueued,
    AlreadyQueued,
    DeferredWhileSyncing,
}

async fn acquire_runtime_sync_slot(task_id: &str, state: &AppState) -> RuntimeSyncAcquireResult {
    let mut syncing = state.syncing_tasks.write().await;

    if syncing.contains(task_id) {
        return RuntimeSyncAcquireResult::AlreadySyncing;
    }

    if syncing.len() >= RUNTIME_SYNC_MAX_CONCURRENCY {
        return RuntimeSyncAcquireResult::CapacityReached;
    }

    syncing.insert(task_id.to_string());
    drop(syncing);
    state.tray_activity_wakeup.notify_one();
    RuntimeSyncAcquireResult::Acquired
}

async fn release_sync_slot(task_id: &str, state: &AppState) {
    let removed = {
        let mut syncing = state.syncing_tasks.write().await;
        syncing.remove(task_id)
    };

    if removed {
        state.runtime_dispatcher_wakeup.notify_waiters();
        state.runtime_sync_slot_released.notify_one();
    }
}

fn runtime_sync_origin_producer_kind(sync_origin: SyncOrigin) -> RuntimeProducerKind {
    match sync_origin {
        SyncOrigin::Manual => RuntimeProducerKind::ManualSync,
        SyncOrigin::Watch => RuntimeProducerKind::WatchSync,
        SyncOrigin::Scheduled => RuntimeProducerKind::ManualSync,
    }
}

fn runtime_sync_producer_id(task_id: &str, sync_origin: SyncOrigin) -> String {
    let scope = match sync_origin {
        SyncOrigin::Manual => "manual",
        SyncOrigin::Watch => "watch",
        SyncOrigin::Scheduled => "scheduled",
    };
    format!("sync:{scope}:{task_id}")
}

fn runtime_conflict_producer_id(
    session_id: &str,
    item_id: &str,
    kind: RuntimeProducerKind,
) -> String {
    let scope = match kind {
        RuntimeProducerKind::ConflictForceCopy => "force-copy",
        RuntimeProducerKind::ConflictRenameThenCopy => "rename-then-copy",
        RuntimeProducerKind::WatchSync => "watch-sync",
        RuntimeProducerKind::ManualSync => "manual-sync",
    };
    format!("conflict:{scope}:{session_id}:{item_id}")
}

async fn register_runtime_producer(
    producer_id: String,
    kind: RuntimeProducerKind,
    target_key: String,
    state: &AppState,
) {
    let producer = RuntimeActiveProducer {
        producer_id: producer_id.clone(),
        kind,
        target_key,
    };
    let mut producers = state.runtime_active_producers.write().await;
    producers.insert(producer_id, producer);
}

fn downstream_watch_task_ids_for_target(
    validated_tasks: &[ValidatedRuntimeTask],
    target_key: &str,
) -> Vec<String> {
    validated_tasks
        .iter()
        .filter(|task| {
            task.watch_mode
                && task
                    .source_keys
                    .iter()
                    .any(|source_key| is_path_overlap(target_key, source_key))
        })
        .map(|task| task.id.clone())
        .collect()
}

async fn remove_queued_runtime_watch_task(
    task_id: &str,
    app: Option<&tauri::AppHandle>,
    state: &AppState,
    reason: &str,
) {
    let queued_removed = {
        let mut queued = state.queued_sync_tasks.write().await;
        if !queued.remove(task_id) {
            false
        } else {
            let mut queue = state.runtime_sync_queue.write().await;
            queue.retain(|queued_task_id| queued_task_id != task_id);
            true
        }
    };

    if queued_removed {
        let Some(app) = app else {
            return;
        };
        emit_runtime_sync_queue_state(app, task_id, false, Some(reason.to_string()));
    }
}

async fn block_downstream_watch_tasks_for_target(
    target_key: &str,
    app: Option<&tauri::AppHandle>,
    state: &AppState,
    reason: &str,
) {
    let runtime_config = {
        let config = state.runtime_config.read().await;
        config.clone()
    };
    let Ok(validated_tasks) = build_validated_runtime_tasks(&runtime_config.tasks) else {
        return;
    };
    let overlapping_watch_task_ids =
        downstream_watch_task_ids_for_target(&validated_tasks, target_key);

    {
        let mut settle = state.runtime_chain_settle_until.write().await;
        for task_id in &overlapping_watch_task_ids {
            settle.remove(task_id);
        }
    }

    for task_id in &overlapping_watch_task_ids {
        {
            let mut pending = state.runtime_pending_sync_tasks.write().await;
            pending.remove(task_id);
        }
        remove_queued_runtime_watch_task(task_id, app, state, reason).await;
    }
}

async fn mark_downstream_watch_tasks_settle_for_target(target_key: &str, state: &AppState) {
    let runtime_config = {
        let config = state.runtime_config.read().await;
        config.clone()
    };
    let Ok(validated_tasks) = build_validated_runtime_tasks(&runtime_config.tasks) else {
        return;
    };
    let overlapping_watch_task_ids =
        downstream_watch_task_ids_for_target(&validated_tasks, target_key);
    if overlapping_watch_task_ids.is_empty() {
        return;
    }

    let deadline = Instant::now() + RUNTIME_DOWNSTREAM_SETTLE_WINDOW;
    let mut settle = state.runtime_chain_settle_until.write().await;
    for task_id in overlapping_watch_task_ids {
        settle
            .entry(task_id)
            .and_modify(|current| {
                if deadline > *current {
                    *current = deadline;
                }
            })
            .or_insert(deadline);
    }
}

async fn finish_runtime_producer(
    producer_id: &str,
    target_key: &str,
    success: bool,
    app: Option<&tauri::AppHandle>,
    state: &AppState,
) {
    if success {
        mark_downstream_watch_tasks_settle_for_target(target_key, state).await;
    } else {
        block_downstream_watch_tasks_for_target(
            target_key,
            app,
            state,
            "Downstream watch sync blocked because the preceding write did not complete successfully.",
        )
        .await;
    }

    {
        let mut producers = state.runtime_active_producers.write().await;
        producers.remove(producer_id);
    }

    state.runtime_dispatcher_wakeup.notify_waiters();
}

async fn enqueue_runtime_sync_task_internal(
    task_id: &str,
    state: &AppState,
) -> RuntimeSyncEnqueueResult {
    {
        let syncing = state.syncing_tasks.read().await;
        if syncing.contains(task_id) {
            drop(syncing);
            let mut pending = state.runtime_pending_sync_tasks.write().await;
            pending.insert(task_id.to_string());
            return RuntimeSyncEnqueueResult::DeferredWhileSyncing;
        }
    }

    let mut queued_set = state.queued_sync_tasks.write().await;
    if !queued_set.insert(task_id.to_string()) {
        return RuntimeSyncEnqueueResult::AlreadyQueued;
    }

    let mut queue = state.runtime_sync_queue.write().await;
    queue.push_back(task_id.to_string());
    state.runtime_dispatcher_wakeup.notify_waiters();

    RuntimeSyncEnqueueResult::Enqueued
}

async fn enqueue_runtime_sync_task(
    task_id: &str,
    app: &tauri::AppHandle,
    state: &AppState,
    reason: Option<String>,
) -> RuntimeSyncEnqueueResult {
    let enqueue_result = enqueue_runtime_sync_task_internal(task_id, state).await;
    if enqueue_result == RuntimeSyncEnqueueResult::Enqueued {
        emit_runtime_sync_queue_state(app, task_id, true, reason);
    }
    enqueue_result
}

#[allow(dead_code)]
async fn dequeue_runtime_sync_task(state: &AppState) -> Option<String> {
    let mut queued_set = state.queued_sync_tasks.write().await;
    let mut queue = state.runtime_sync_queue.write().await;
    let next = queue.pop_front();
    if let Some(task_id) = &next {
        queued_set.remove(task_id);
    }
    next
}

async fn take_runtime_pending_sync_task(task_id: &str, state: &AppState) -> bool {
    let mut pending = state.runtime_pending_sync_tasks.write().await;
    pending.remove(task_id)
}

async fn remove_runtime_sync_task_state(task_id: &str, state: &AppState) {
    {
        let mut pending = state.runtime_pending_sync_tasks.write().await;
        pending.remove(task_id);
    }

    {
        let mut settle = state.runtime_chain_settle_until.write().await;
        settle.remove(task_id);
    }

    let mut queued = state.queued_sync_tasks.write().await;
    let mut queue = state.runtime_sync_queue.write().await;
    queued.remove(task_id);
    queue.retain(|queued_task_id| queued_task_id != task_id);
}

fn can_enqueue_runtime_watch_bootstrap_task(
    task_id: &str,
    syncing_tasks: &HashSet<String>,
    queued_tasks: &HashSet<String>,
    pending_tasks: &HashSet<String>,
) -> bool {
    !syncing_tasks.contains(task_id)
        && !queued_tasks.contains(task_id)
        && !pending_tasks.contains(task_id)
}

async fn enqueue_runtime_watch_bootstrap_tasks(
    task_ids: &[String],
    state: &AppState,
) -> Vec<String> {
    if task_ids.is_empty() {
        return Vec::new();
    }

    let syncing_tasks = {
        let syncing = state.syncing_tasks.read().await;
        syncing.clone()
    };
    let queued_tasks = {
        let queued = state.queued_sync_tasks.read().await;
        queued.clone()
    };
    let pending_tasks = {
        let pending = state.runtime_pending_sync_tasks.read().await;
        pending.clone()
    };

    let mut enqueued_task_ids = Vec::new();
    for task_id in task_ids {
        if !can_enqueue_runtime_watch_bootstrap_task(
            task_id,
            &syncing_tasks,
            &queued_tasks,
            &pending_tasks,
        ) {
            continue;
        }

        if enqueue_runtime_sync_task_internal(task_id, state).await
            == RuntimeSyncEnqueueResult::Enqueued
        {
            enqueued_task_ids.push(task_id.clone());
        }
    }

    enqueued_task_ids
}

fn emit_runtime_watch_bootstrap_queue_state(
    task_ids: &[String],
    reason: &str,
    app: &tauri::AppHandle,
) {
    for task_id in task_ids {
        emit_runtime_sync_queue_state(app, task_id, true, Some(reason.to_string()));
    }
}

fn should_reconcile_runtime_watchers_for_volume_change(
    mounted: &[String],
    unmounted: &[String],
) -> bool {
    !mounted.is_empty() || !unmounted.is_empty()
}

async fn reconcile_runtime_watchers_for_volume_change(
    app: tauri::AppHandle,
    state: AppState,
) -> Result<(), String> {
    let _apply_guard = state.runtime_config_apply_lock.clone().lock_owned().await;
    reconcile_runtime_watchers(app, state).await
}

fn schedule_runtime_watch_reconcile_for_volume_change(app: tauri::AppHandle, state: AppState) {
    tauri::async_runtime::spawn(async move {
        if let Err(error) =
            reconcile_runtime_watchers_for_volume_change(app.clone(), state.clone()).await
        {
            state.log_manager.log(
                "warning",
                &format!("Runtime watch reconcile after volume change failed: {error}"),
                None,
            );
        }
    });
}

struct RuntimeDispatchContext<'a> {
    queue: &'a VecDeque<String>,
    queued_set: &'a HashSet<String>,
    syncing_tasks: &'a HashSet<String>,
    watch_upstreams: &'a HashMap<String, HashSet<String>>,
    source_keys: &'a HashMap<String, Vec<String>>,
    active_producers: &'a HashMap<String, RuntimeActiveProducer>,
    settle_until: &'a HashMap<String, Instant>,
    now: Instant,
}

fn select_runtime_dispatch_candidate(
    context: RuntimeDispatchContext<'_>,
) -> RuntimeDispatchSelection {
    let RuntimeDispatchContext {
        queue,
        queued_set,
        syncing_tasks,
        watch_upstreams,
        source_keys,
        active_producers,
        settle_until,
        now,
    } = context;
    let mut next_deadline: Option<Instant> = None;

    for task_id in queue {
        let Some(task_source_keys) = source_keys.get(task_id) else {
            continue;
        };

        let blocked_by_upstream =
            watch_upstreams
                .get(task_id)
                .into_iter()
                .flatten()
                .any(|upstream_id| {
                    syncing_tasks.contains(upstream_id) || queued_set.contains(upstream_id)
                });
        if blocked_by_upstream {
            continue;
        }

        let blocked_by_producer = active_producers.values().any(|producer| {
            let _ = &producer.producer_id;
            let _ = producer.kind;
            task_source_keys
                .iter()
                .any(|source_key| is_path_overlap(&producer.target_key, source_key))
        });
        if blocked_by_producer {
            continue;
        }

        if let Some(deadline) = settle_until.get(task_id) {
            if *deadline > now {
                next_deadline = match next_deadline {
                    Some(current) if current <= *deadline => Some(current),
                    _ => Some(*deadline),
                };
                continue;
            }
        }

        return RuntimeDispatchSelection {
            candidate_task_id: Some(task_id.clone()),
            next_deadline,
        };
    }

    RuntimeDispatchSelection {
        candidate_task_id: None,
        next_deadline,
    }
}

async fn dequeue_runtime_sync_task_by_id(task_id: &str, state: &AppState) -> bool {
    let removed = {
        let mut queued_set = state.queued_sync_tasks.write().await;
        queued_set.remove(task_id)
    };
    if !removed {
        return false;
    }

    let mut queue = state.runtime_sync_queue.write().await;
    queue.retain(|queued_task_id| queued_task_id != task_id);
    true
}

fn schedule_runtime_sync_dispatcher(app: tauri::AppHandle, state: AppState) {
    tauri::async_runtime::spawn(async move {
        let should_start = {
            let mut running = state.runtime_dispatcher_running.lock().await;
            if *running {
                false
            } else {
                *running = true;
                true
            }
        };

        if !should_start {
            return;
        }

        loop {
            let runtime_config = {
                let config = state.runtime_config.read().await;
                config.clone()
            };

            let validated_tasks = match build_validated_runtime_tasks(&runtime_config.tasks) {
                Ok(tasks) => tasks,
                Err(_) => break,
            };
            let watch_upstreams = build_runtime_watch_upstreams(&validated_tasks);
            let source_keys: HashMap<String, Vec<String>> = validated_tasks
                .iter()
                .filter(|task| task.watch_mode)
                .map(|task| (task.id.clone(), task.source_keys.clone()))
                .collect();
            let queue = {
                let queue = state.runtime_sync_queue.read().await;
                queue.clone()
            };
            let has_queued = !queue.is_empty();
            if !has_queued {
                break;
            }
            let queued_set = {
                let queued_set = state.queued_sync_tasks.read().await;
                queued_set.clone()
            };
            let syncing_tasks = {
                let syncing = state.syncing_tasks.read().await;
                syncing.clone()
            };
            let current_syncing = syncing_tasks.len();
            let active_producers = {
                let producers = state.runtime_active_producers.read().await;
                producers.clone()
            };
            let settle_until = {
                let settle = state.runtime_chain_settle_until.read().await;
                settle.clone()
            };

            if should_wait_for_runtime_slot(has_queued, current_syncing) {
                state.runtime_dispatcher_wakeup.notified().await;
                continue;
            }

            let selection = select_runtime_dispatch_candidate(RuntimeDispatchContext {
                queue: &queue,
                queued_set: &queued_set,
                syncing_tasks: &syncing_tasks,
                watch_upstreams: &watch_upstreams,
                source_keys: &source_keys,
                active_producers: &active_producers,
                settle_until: &settle_until,
                now: Instant::now(),
            });

            let Some(task_id) = selection.candidate_task_id else {
                if let Some(deadline) = selection.next_deadline {
                    let sleep_for = deadline.saturating_duration_since(Instant::now());
                    tokio::select! {
                        _ = tokio::time::sleep(sleep_for) => {}
                        _ = state.runtime_dispatcher_wakeup.notified() => {}
                    }
                } else {
                    state.runtime_dispatcher_wakeup.notified().await;
                }
                continue;
            };

            if !dequeue_runtime_sync_task_by_id(&task_id, &state).await {
                continue;
            }

            emit_runtime_sync_queue_state(&app, &task_id, false, None);

            let app_for_sync = app.clone();
            let state_for_sync = state.clone();
            tauri::async_runtime::spawn(async move {
                runtime_sync_task(task_id, app_for_sync, state_for_sync).await;
            });
        }

        {
            let mut running = state.runtime_dispatcher_running.lock().await;
            *running = false;
        }

        let has_queued = {
            let queue = state.runtime_sync_queue.read().await;
            !queue.is_empty()
        };

        if should_reschedule_runtime_dispatcher(has_queued) {
            schedule_runtime_sync_dispatcher(app.clone(), state.clone());
        }
    });
}

fn should_wait_for_runtime_slot(has_queued: bool, current_syncing: usize) -> bool {
    has_queued && current_syncing >= RUNTIME_SYNC_MAX_CONCURRENCY
}

fn should_reschedule_runtime_dispatcher(has_queued: bool) -> bool {
    has_queued
}

#[cfg(test)]
mod runtime_dispatcher_tests {
    use super::{
        should_reschedule_runtime_dispatcher, should_wait_for_runtime_slot,
        RUNTIME_SYNC_MAX_CONCURRENCY,
    };

    #[test]
    fn waits_for_slot_release_only_when_full_and_queued() {
        assert!(should_wait_for_runtime_slot(
            true,
            RUNTIME_SYNC_MAX_CONCURRENCY
        ));
        assert!(!should_wait_for_runtime_slot(
            true,
            RUNTIME_SYNC_MAX_CONCURRENCY - 1
        ));
        assert!(!should_wait_for_runtime_slot(
            false,
            RUNTIME_SYNC_MAX_CONCURRENCY
        ));
    }

    #[test]
    fn reschedules_only_when_queue_has_work_after_shutdown() {
        assert!(should_reschedule_runtime_dispatcher(true));
        assert!(!should_reschedule_runtime_dispatcher(false));
    }
}

async fn runtime_get_state_internal(state: &AppState) -> RuntimeState {
    let watching_tasks = {
        let manager = state.watcher_manager.read().await;
        manager.get_watching_tasks()
    };
    let syncing_tasks = {
        let syncing = state.syncing_tasks.read().await;
        syncing.iter().cloned().collect()
    };
    let queued_tasks = {
        let queue = state.runtime_sync_queue.read().await;
        queue.iter().cloned().collect()
    };
    let dry_running_tasks = {
        let running = state.dry_running_tasks.read().await;
        running.iter().cloned().collect()
    };

    RuntimeState {
        watching_tasks,
        syncing_tasks,
        queued_tasks,
        dry_running_tasks,
    }
}

async fn set_auto_unmount_session_disabled_internal(
    task_id: &str,
    disabled: bool,
    state: &AppState,
) {
    let mut disabled_tasks = state.auto_unmount_session_disabled_tasks.write().await;
    if disabled {
        disabled_tasks.insert(task_id.to_string());
    } else {
        disabled_tasks.remove(task_id);
    }
}

async fn is_auto_unmount_session_disabled_internal(task_id: &str, state: &AppState) -> bool {
    let disabled_tasks = state.auto_unmount_session_disabled_tasks.read().await;
    disabled_tasks.contains(task_id)
}

async fn prune_auto_unmount_session_disabled_tasks(
    valid_task_ids: &HashSet<String>,
    state: &AppState,
) {
    let mut disabled_tasks = state.auto_unmount_session_disabled_tasks.write().await;
    disabled_tasks.retain(|task_id| valid_task_ids.contains(task_id));
}

async fn try_acquire_task_operation(
    task_id: &str,
    kind: TaskOperationKind,
    state: &AppState,
) -> Result<(), String> {
    let mut active = state.active_task_operations.write().await;
    if let Some(existing) = active.get(task_id) {
        return Err(format!(
            "Task '{task_id}' is busy with another operation ({existing:?})"
        ));
    }
    active.insert(task_id.to_string(), kind);
    Ok(())
}

async fn release_task_operation(task_id: &str, state: &AppState) {
    let mut active = state.active_task_operations.write().await;
    active.remove(task_id);
}

async fn load_sync_task_by_id(task_id: &str, state: &AppState) -> Result<SyncTaskRecord, String> {
    input_validation::validate_task_id(task_id).map_err(|e| e.to_string())?;
    let tasks = state
        .config_store
        .load_tasks()
        .map_err(config_store_error_to_string)?;
    tasks
        .into_iter()
        .find(|task| task.id == task_id)
        .ok_or_else(|| format!("Sync task not found: {task_id}"))
}

fn maybe_activate_settings_path_access(
    settings: &AppSettings,
    state: &AppState,
) -> Result<(), String> {
    security_scoped::activate_settings_path_access(
        settings,
        state.security_scoped_access_manager.as_ref(),
    )
}

async fn activate_task_path_access(task_id: &str, state: &AppState) -> Result<(), String> {
    let task = load_sync_task_by_id(task_id, state).await?;
    security_scoped::activate_sync_task_path_access(
        &task,
        state.security_scoped_access_manager.as_ref(),
    )
}

async fn maybe_activate_task_path_access(task_id: &str, state: &AppState) -> Result<(), String> {
    match activate_task_path_access(task_id, state).await {
        Ok(()) => Ok(()),
        Err(error) if error.contains("Sync task not found:") => Ok(()),
        Err(error) => Err(error),
    }
}

async fn load_canonical_config(
    state: &AppState,
) -> Result<
    (
        AppSettings,
        Vec<SyncTaskRecord>,
        Vec<ExclusionSetRecord>,
        Vec<SaveRuleTemplateRecord>,
    ),
    String,
> {
    let settings = state
        .config_store
        .load_settings()
        .map_err(config_store_error_to_string)?;
    let tasks = state
        .config_store
        .load_tasks()
        .map_err(config_store_error_to_string)?;
    let exclusion_sets = state
        .config_store
        .load_exclusion_sets()
        .map_err(config_store_error_to_string)?;
    let save_rule_templates = state
        .config_store
        .load_save_rule_templates()
        .map_err(config_store_error_to_string)?;

    if let Err(error) = maybe_activate_settings_path_access(&settings, state) {
        eprintln!("[Sandbox] Failed to activate settings bookmark: {error}");
    }
    for task in &tasks {
        if let Err(error) = security_scoped::activate_sync_task_path_access(
            task,
            state.security_scoped_access_manager.as_ref(),
        ) {
            eprintln!(
                "[Sandbox] Failed to activate task bookmark for '{}': {}",
                task.id, error
            );
        }
    }

    Ok((settings, tasks, exclusion_sets, save_rule_templates))
}

async fn stop_control_plane_listener(state: AppState) -> Result<(), String> {
    let handle = {
        let mut control_plane = state.control_plane_handle.lock().await;
        control_plane.take()
    };

    if let Some(handle) = handle {
        handle.shutdown.cancel();
    }

    Ok(())
}

async fn start_control_plane_listener(
    app: tauri::AppHandle,
    state: AppState,
) -> Result<(), String> {
    let already_running = {
        let control_plane = state.control_plane_handle.lock().await;
        control_plane.is_some()
    };
    if already_running {
        return Ok(());
    }

    let socket_path = control_plane::default_socket_path()?;
    let app_for_handler = app.clone();
    let state_for_handler = state.clone();
    let handle = control_plane::start_listener(socket_path, move |request| {
        let app = app_for_handler.clone();
        let state = state_for_handler.clone();
        async move { handle_control_plane_request(request, app, state).await }
    })
    .await?;

    let mut control_plane = state.control_plane_handle.lock().await;
    if control_plane.is_none() {
        *control_plane = Some(handle);
    } else {
        handle.shutdown.cancel();
    }
    Ok(())
}

async fn sync_control_plane_listener(
    app: tauri::AppHandle,
    state: AppState,
    enabled: bool,
) -> Result<(), String> {
    if enabled {
        start_control_plane_listener(app, state).await
    } else {
        stop_control_plane_listener(state).await
    }
}

async fn apply_canonical_config_to_runtime(
    app: tauri::AppHandle,
    state: AppState,
) -> Result<RuntimeState, String> {
    let _apply_guard = state.runtime_config_apply_lock.clone().lock_owned().await;
    let (settings, tasks, exclusion_sets, save_rule_templates) =
        load_canonical_config(&state).await?;

    validate_settings_record(&settings)?;
    validate_sync_task_records(&tasks)?;
    for set in &exclusion_sets {
        input_validation::validate_exclude_patterns(&set.patterns).map_err(|e| e.to_string())?;
    }
    validate_save_rule_templates(&save_rule_templates).map_err(config_store_error_to_string)?;

    let valid_task_ids: HashSet<String> = tasks.iter().map(|task| task.id.clone()).collect();
    let payload = RuntimeConfigPayload {
        tasks: tasks.iter().map(to_runtime_task_record).collect(),
        exclusion_sets: exclusion_sets
            .iter()
            .map(to_runtime_exclusion_set_record)
            .collect(),
        save_rule_templates,
        settings: to_runtime_settings_record(&settings),
    };

    {
        let mut config = state.runtime_config.write().await;
        *config = payload;
    }
    prune_auto_unmount_session_disabled_tasks(&valid_task_ids, &state).await;

    reconcile_runtime_watchers(app.clone(), state.clone()).await?;
    state.recurring_scheduler_wakeup.notify_waiters();

    if state
        .runtime_initial_watch_bootstrapped
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_ok()
    {
        enqueue_initial_runtime_watch_syncs(app.clone(), state.clone()).await;
    }

    Ok(runtime_get_state_internal(&state).await)
}

fn next_mcp_job_id(kind: McpJobKind, seq: u64) -> String {
    let prefix = match kind {
        McpJobKind::Sync => "sync",
        McpJobKind::DryRun => "dry-run",
        McpJobKind::OrphanScan => "orphan-scan",
    };
    format!("mcp-{prefix}-{}-{seq}", unix_now_ms())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SyncOrigin {
    Manual,
    Watch,
    Scheduled,
}

fn sync_event_origin(sync_origin: SyncOrigin) -> SyncEventOrigin {
    match sync_origin {
        SyncOrigin::Manual => SyncEventOrigin::Manual,
        SyncOrigin::Watch => SyncEventOrigin::Watch,
        SyncOrigin::Scheduled => SyncEventOrigin::Scheduled,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RuntimeAutoUnmountDecision {
    SkipDisabled,
    SkipDueConflicts,
    RequestConfirmation,
    UnmountNow,
}

/// 자동 unmount 대상이 되는 추가 소스 (볼륨 UUID 소스만).
fn runtime_task_extra_uuid_sources(task: &RuntimeSyncTask) -> Vec<String> {
    task.extra_sources
        .iter()
        .filter(|source| has_uuid_source_prefix(source))
        .cloned()
        .collect()
}

fn decide_runtime_auto_unmount(
    auto_unmount: bool,
    has_pending_conflicts: bool,
    files_copied: u64,
) -> RuntimeAutoUnmountDecision {
    if !auto_unmount {
        return RuntimeAutoUnmountDecision::SkipDisabled;
    }
    if has_pending_conflicts {
        return RuntimeAutoUnmountDecision::SkipDueConflicts;
    }
    if files_copied == 0 {
        return RuntimeAutoUnmountDecision::RequestConfirmation;
    }
    RuntimeAutoUnmountDecision::UnmountNow
}

struct ConflictReviewContext<'a> {
    task_id: &'a str,
    task_name: &'a str,
    source_root: &'a Path,
    target_root: &'a Path,
    candidates: &'a [TargetNewerConflictCandidate],
    origin: SyncOrigin,
}

async fn create_conflict_review_session<R: tauri::Runtime>(
    context: ConflictReviewContext<'_>,
    state: &AppState,
    app: &tauri::AppHandle<R>,
) -> Option<String> {
    let ConflictReviewContext {
        task_id,
        task_name,
        source_root,
        target_root,
        candidates,
        origin,
    } = context;
    if candidates.is_empty() {
        return None;
    }

    let deduped_candidates = dedupe_conflict_candidates_by_target_path(candidates);
    let incoming_items: Vec<TargetNewerConflictItem> = deduped_candidates
        .iter()
        .enumerate()
        .map(|(index, candidate)| build_conflict_item(index + 1, candidate))
        .collect();
    let source_root_key = source_root.to_string_lossy().to_string();
    let target_root_key = target_root.to_string_lossy().to_string();

    let (session_id, removed_session_ids, created_new, added_count, updated_count) = {
        let mut sessions = state.conflict_review_sessions.write().await;
        let matching_session_ids = pending_conflict_session_ids_for_task_roots(
            &sessions,
            task_id,
            &source_root_key,
            &target_root_key,
        );

        if let Some(primary_session_id) = matching_session_ids.first().cloned() {
            let duplicate_session_ids: Vec<String> =
                matching_session_ids.iter().skip(1).cloned().collect();
            let duplicate_items: Vec<TargetNewerConflictItem> = matching_session_ids
                .iter()
                .skip(1)
                .filter_map(|session_id| sessions.remove(session_id))
                .flat_map(|session| session.items)
                .collect();

            let session = sessions
                .get_mut(&primary_session_id)
                .expect("primary conflict review session should exist");
            session.task_name = task_name.to_string();
            session.source_root = source_root_key.clone();
            session.target_root = target_root_key.clone();

            let mut added_count = 0usize;
            let mut updated_count = 0usize;
            for item in duplicate_items {
                if item.status == ConflictItemStatus::Pending {
                    if merge_pending_conflict_item_into_session(session, item) {
                        updated_count += 1;
                    } else {
                        added_count += 1;
                    }
                } else {
                    append_resolved_conflict_item_to_session(session, item);
                }
            }
            for item in incoming_items {
                if merge_pending_conflict_item_into_session(session, item) {
                    updated_count += 1;
                } else {
                    added_count += 1;
                }
            }

            (
                primary_session_id,
                duplicate_session_ids,
                false,
                added_count,
                updated_count,
            )
        } else {
            let seq = state.conflict_review_seq.fetch_add(1, Ordering::SeqCst) + 1;
            let session_id = session_id_for_task(task_id, seq);
            let session = ConflictReviewSession {
                id: session_id.clone(),
                task_id: task_id.to_string(),
                task_name: task_name.to_string(),
                source_root: source_root_key,
                target_root: target_root_key,
                origin: if origin == SyncOrigin::Watch {
                    ConflictSessionOrigin::Watch
                } else {
                    ConflictSessionOrigin::Manual
                },
                created_at_unix_ms: unix_now_ms(),
                items: incoming_items,
            };
            let added_count = session.items.len();
            sessions.insert(session_id.clone(), session);
            (session_id, Vec::new(), true, added_count, 0)
        }
    };

    if created_new {
        state.log_manager.log_with_category(
            "warning",
            &format!(
                "Target newer conflicts detected: {} item(s). Session: {}",
                candidates.len(),
                session_id
            ),
            Some(task_id.to_string()),
            LogCategory::Other,
        );
    } else {
        state.log_manager.log_with_category(
            "warning",
            &format!(
                "Target newer conflicts merged into existing review session: detected={} added={} updated={} session={}",
                candidates.len(),
                added_count,
                updated_count,
                session_id
            ),
            Some(task_id.to_string()),
            LogCategory::Other,
        );
    }

    emit_conflict_review_queue_changed(app, state).await;
    let pending_count = {
        let sessions = state.conflict_review_sessions.read().await;
        sessions
            .get(&session_id)
            .map(|session| pending_conflict_count(&session.items))
            .unwrap_or(0)
    };
    let _ = app.emit(
        "conflict-review-session-updated",
        ConflictReviewSessionUpdatedEvent {
            session_id: session_id.clone(),
            pending_count,
        },
    );
    for removed_session_id in removed_session_ids {
        let _ = app.emit(
            "conflict-review-session-updated",
            ConflictReviewSessionUpdatedEvent {
                session_id: removed_session_id,
                pending_count: 0,
            },
        );
    }
    if origin != SyncOrigin::Manual {
        if let Err(error) = open_conflict_review_window_internal(&session_id, app, state).await {
            state.log_manager.log_with_category(
                "warning",
                &format!("Failed to present conflict review window: {error}"),
                Some(task_id.to_string()),
                LogCategory::Other,
            );
        }
    }
    Some(session_id)
}

async fn maybe_notify_conflict_for_watch(
    app: &tauri::AppHandle,
    task_name: &str,
    conflict_count: usize,
) {
    let Some(main_window) = app.get_webview_window("main") else {
        return;
    };
    let main_visible = main_window.is_visible().unwrap_or(true);
    if main_visible {
        return;
    }

    #[cfg(target_os = "macos")]
    {
        use tauri_plugin_notification::NotificationExt;
        let _ = app
            .notification()
            .builder()
            .title("SyncWatcher")
            .body(format!(
                "Watch conflict detected in '{}': {} file(s) need review.",
                task_name, conflict_count
            ))
            .show();
    }
}

struct SyncExecutionRequest {
    task_id: String,
    task_name: String,
    source: PathBuf,
    target: PathBuf,
    checksum_mode: bool,
    verify_after_copy: bool,
    exclude_patterns: Vec<String>,
    save_rule: Option<SaveRuleTemplateRecord>,
    app: tauri::AppHandle,
    state: AppState,
    sync_slot_pre_acquired: bool,
    sync_origin: SyncOrigin,
    external_cancel_token: Option<CancellationToken>,
    mcp_job_id: Option<String>,
    file_batch_channel: Option<Channel<SyncFileBatchEvent>>,
    prepared_dry_run_artifact: Option<DryRunArtifact>,
}

async fn execute_sync_internal(
    context: SyncExecutionRequest,
) -> Result<SyncExecutionResult, SyncExecutionFailure> {
    let SyncExecutionRequest {
        task_id,
        task_name,
        source,
        target,
        checksum_mode,
        verify_after_copy,
        exclude_patterns,
        save_rule,
        app,
        state,
        sync_slot_pre_acquired,
        sync_origin,
        external_cancel_token,
        mcp_job_id,
        file_batch_channel,
        prepared_dry_run_artifact,
    } = context;
    if !sync_slot_pre_acquired && !acquire_sync_slot(&task_id, &state).await {
        return Err(SyncExecutionFailure::new(
            "Task is already syncing".to_string(),
        ));
    }
    try_acquire_task_operation(&task_id, TaskOperationKind::Sync, &state)
        .await
        .map_err(SyncExecutionFailure::new)?;
    if sync_origin == SyncOrigin::Manual {
        emit_runtime_sync_state(&app, &task_id, true, sync_event_origin(sync_origin), None);
    }

    let recurring_history_detail_entries = Arc::new(StdMutex::new(Vec::new()));
    let sync_result = async {
        let requested_source = source.to_string_lossy().to_string();
        let requested_target = target.to_string_lossy().to_string();
        maybe_activate_task_path_access(&task_id, &state)
            .await
            .map_err(SyncExecutionFailure::new)?;
        let (run_sources, target) =
            resolve_task_run_paths(&task_id, &source, &target, false, &state)
                .await
                .map_err(SyncExecutionFailure::new)?;
        let source = run_sources.primary.clone();
        ensure_non_overlapping_paths(&source, &target).map_err(SyncExecutionFailure::new)?;
        log_skipped_sources(&task_id, &run_sources, &state);
        let source_position = run_sources.primary_position;
        let extra_sources = run_sources.extras;

        // Validate all inputs
        input_validation::validate_task_id(&task_id)
            .map_err(|e| e.to_string())
            .map_err(SyncExecutionFailure::new)?;
        input_validation::validate_path_argument(source.to_str().unwrap_or(""))
            .map_err(|e| e.to_string())
            .map_err(SyncExecutionFailure::new)?;
        input_validation::validate_path_argument(target.to_str().unwrap_or(""))
            .map_err(|e| e.to_string())
            .map_err(SyncExecutionFailure::new)?;
        input_validation::validate_exclude_patterns(&exclude_patterns)
            .map_err(|e| e.to_string())
            .map_err(SyncExecutionFailure::new)?;
        let target_key = resolved_path_key(target.to_str().unwrap_or(""))
            .map_err(SyncExecutionFailure::new)?;
        let producer_id = runtime_sync_producer_id(&task_id, sync_origin);
        register_runtime_producer(
            producer_id.clone(),
            runtime_sync_origin_producer_kind(sync_origin),
            target_key.clone(),
            &state,
        )
        .await;
        let sync_result = async {
            // 취소 토큰 생성 및 등록
            let cancel_token = CancellationToken::new();
            if let Some(external_cancel_token) = external_cancel_token {
                let forward_cancel = cancel_token.clone();
                tauri::async_runtime::spawn(async move {
                    external_cancel_token.cancelled().await;
                    forward_cancel.cancel();
                });
            }
            {
                let mut tokens = state.cancel_tokens.write().await;
                tokens.insert(task_id.clone(), cancel_token.clone());
            }

            let engine = SyncEngine::new(source.clone(), target.clone())
                .with_source_position(source_position)
                .with_extra_sources(extra_sources.clone());
            let options = SyncOptions {
                checksum_mode,
                preserve_permissions: true,
                preserve_times: true,
                verify_after_copy,
                exclude_patterns,
                save_rule,
                copy_history: load_task_copy_history(&task_id, &requested_target, &target, &state),
            };

            // 동기화 실행 (취소 토큰과 함께)
            let task_id_clone = task_id.clone();
            let progress_state = SyncProgressState::new();
            let sync_live_state = SyncLiveState::new();
            let log_manager = state.log_manager.clone();
            let task_id_for_log = task_id.clone();
            let app_for_log = app.clone(); // For log events
            let recurring_history_detail_entries_for_progress =
                recurring_history_detail_entries.clone();
            let mcp_jobs = state.mcp_jobs.clone();
            let mcp_job_id_for_progress = mcp_job_id.clone();
            let sync_event_origin_value = sync_event_origin(sync_origin);
            let task_id_for_file_batch = task_id.clone();
            let app_for_file_batch = app.clone();
            let file_batch_channel_for_file_batch = file_batch_channel.clone();
            let sync_event_origin_for_file_batch = sync_event_origin_value;
            let sync_live_state_for_file_batch = sync_live_state.clone();
            let task_id_for_progress = task_id.clone();
            let app_for_progress = app.clone();
            let mcp_jobs_for_progress = mcp_jobs.clone();
            let sync_event_origin_for_progress = sync_event_origin_value;

            let operation_result = async {
                let (dry_run_plan, target_newer_conflicts) =
                    // 캐시된 계획은 미리보기와 똑같이 실행한다. 복사 기록으로 건너뛴 파일은
                    // 캐시 후보에 없으므로, 복사 직전에 엔진이 그 소스와 타깃 폴더가 그대로인지
                    // 따로 확인한다 (ADR-0040).
                    if let Some(artifact) = prepared_dry_run_artifact.as_ref() {
                    let validating_progress = sync_engine::types::SyncProgress {
                        phase: SyncProgressPhase::ValidatingDryRun,
                        current_file: Some("Validating cached Dry Run...".to_string()),
                        total_files: artifact.candidates.len() as u64,
                        processed_files: 0,
                        total_bytes: 0,
                        processed_bytes: 0,
                        bytes_copied_current_file: 0,
                        current_file_total_bytes: 0,
                    };
                    let validating_event = sync_progress_event(
                        &task_id,
                        sync_event_origin_value,
                        &validating_progress,
                    );
                    emit_sync_progress(&app, &validating_event);
                    try_update_mcp_progress_from_sync_event(
                        &mcp_jobs,
                        mcp_job_id.as_deref(),
                        &validating_event,
                    );

                    validate_dry_run_artifact(
                        artifact,
                        DryRunArtifactContext {
                            raw_source: &requested_source,
                            raw_target: &requested_target,
                            source: &source,
                            extra_sources: &extra_sources,
                            target: &target,
                            checksum_mode,
                            exclude_patterns: &options.exclude_patterns,
                            save_rule: options.save_rule.as_ref(),
                        },
                        Some(&cancel_token),
                    )
                    .await
                    .map_err(SyncExecutionFailure::new)?;
                    ensure_dry_run_artifact_copy_history_matches(
                        artifact,
                        options.copy_history.as_deref(),
                    )
                    .map_err(SyncExecutionFailure::new)?;

                    let validated_progress = sync_engine::types::SyncProgress {
                        phase: SyncProgressPhase::ValidatingDryRun,
                        current_file: Some("Cached Dry Run validated".to_string()),
                        total_files: artifact.candidates.len() as u64,
                        processed_files: artifact.candidates.len() as u64,
                        total_bytes: 0,
                        processed_bytes: 0,
                        bytes_copied_current_file: 0,
                        current_file_total_bytes: 0,
                    };
                    let validated_event = sync_progress_event(
                        &task_id,
                        sync_event_origin_value,
                        &validated_progress,
                    );
                    emit_sync_progress(&app, &validated_event);
                    try_update_mcp_progress_from_sync_event(
                        &mcp_jobs,
                        mcp_job_id.as_deref(),
                        &validated_event,
                    );

                        (artifact.result.clone(), artifact.target_newer_conflicts.clone())
                    } else {
                        let progress_state_for_plan = progress_state.clone();
                        let log_manager_for_plan = log_manager.clone();
                        let recurring_entries_for_plan =
                            recurring_history_detail_entries_for_progress.clone();
                        let task_id_for_log_plan = task_id_for_log.clone();
                        let task_id_for_progress_plan = task_id_for_progress.clone();
                        let app_for_log_plan = app_for_log.clone();
                        let app_for_progress_plan = app_for_progress.clone();
                        let mcp_jobs_for_plan = mcp_jobs_for_progress.clone();
                        let mcp_job_id_for_plan = mcp_job_id_for_progress.clone();
                        let sync_origin_for_plan = sync_event_origin_for_progress;
                        engine
                            .prepare_sync_plan_with_progress_and_cancel(
                                &options,
                                cancel_token.clone(),
                                move |progress| {
                                    handle_live_sync_progress(LiveSyncProgressContext {
                                        progress_state: &progress_state_for_plan,
                                        task_id_for_log: &task_id_for_log_plan,
                                        app_for_log: &app_for_log_plan,
                                        log_manager: &log_manager_for_plan,
                                        recurring_history_detail_entries: &recurring_entries_for_plan,
                                        task_id_for_progress: &task_id_for_progress_plan,
                                        progress_origin: sync_origin_for_plan,
                                        app_for_progress: &app_for_progress_plan,
                                        mcp_jobs: &mcp_jobs_for_plan,
                                        mcp_job_id: mcp_job_id_for_plan.as_deref(),
                                        progress: &progress,
                                    });
                                },
                                |_, _| {},
                            )
                            .await
                            .map_err(|error| format!("{:#}", error))
                            .map_err(SyncExecutionFailure::new)?
                    };

                if cancel_token.is_cancelled() {
                    return Err(SyncExecutionFailure::new(
                        SYNC_CANCELLED_BY_USER_ERROR.to_string(),
                    ));
                }

                let target_preflight = preflight_target_path(&target, true)
                    .await
                    .map_err(SyncExecutionFailure::new)?;

                state.log_manager.log_with_category(
                    "info",
                    "Sync started",
                    Some(task_id.clone()),
                    LogCategory::SyncStarted,
                );
                if target_preflight.kind == TargetPreflightKind::CreatedDirectory {
                    state.log_manager.log_with_category(
                        "info",
                        &format!("Target directory created: {}", target_preflight.path),
                        Some(task_id.clone()),
                        LogCategory::Other,
                    );
                }

                let copy_result = tokio::select! {
                    res = engine.sync_files_from_dry_run(&dry_run_plan, &options, {
                        let progress_state_for_copy = progress_state.clone();
                        let log_manager_for_copy = log_manager.clone();
                        let recurring_entries_for_copy = recurring_history_detail_entries_for_progress.clone();
                        let task_id_for_log_copy = task_id_for_log.clone();
                        let task_id_for_progress_copy = task_id_for_progress.clone();
                        let app_for_log_copy = app_for_log.clone();
                        let app_for_progress_copy = app_for_progress.clone();
                        let mcp_jobs_for_copy = mcp_jobs_for_progress.clone();
                        let mcp_job_id_for_copy = mcp_job_id_for_progress.clone();
                        let sync_origin_for_copy = sync_event_origin_for_progress;
                        move |progress| {
                            handle_live_sync_progress(LiveSyncProgressContext {
                                progress_state: &progress_state_for_copy,
                                task_id_for_log: &task_id_for_log_copy,
                                app_for_log: &app_for_log_copy,
                                log_manager: &log_manager_for_copy,
                                recurring_history_detail_entries: &recurring_entries_for_copy,
                                task_id_for_progress: &task_id_for_progress_copy,
                                progress_origin: sync_origin_for_copy,
                                app_for_progress: &app_for_progress_copy,
                                mcp_jobs: &mcp_jobs_for_copy,
                                mcp_job_id: mcp_job_id_for_copy.as_deref(),
                                progress: &progress,
                            });
                        }
                    }, move |entry| {
                        let now = Instant::now();
                        if let Some(entries) = sync_live_state_for_file_batch.record_entry(entry, now) {
                            let event = SyncFileBatchEvent {
                                task_id: task_id_for_file_batch.clone(),
                                origin: sync_event_origin_for_file_batch,
                                entries,
                            };
                            emit_sync_file_batch(
                                &app_for_file_batch,
                                file_batch_channel_for_file_batch.as_ref(),
                                &event,
                            );
                        }
                    }) => {
                        if let Some(entries) = sync_live_state.flush_pending_entries() {
                            let event = SyncFileBatchEvent {
                                task_id: task_id.clone(),
                                origin: sync_event_origin_value,
                                entries,
                            };
                            emit_sync_file_batch(&app, file_batch_channel.as_ref(), &event);
                        }
                        if let Some(batch) = progress_state.flush_logs() {
                            capture_recurring_schedule_detail_entries(
                                &recurring_history_detail_entries_for_progress,
                                &batch,
                            );
                            log_manager.log_batch_entries(
                                batch,
                                Some(task_id.clone()),
                                Some(&app),
                            );
                        }
                        res
                    },
                    _ = cancel_token.cancelled() => {
                        if let Some(entries) = sync_live_state.flush_pending_entries() {
                            let event = SyncFileBatchEvent {
                                task_id: task_id.clone(),
                                origin: sync_event_origin_value,
                                entries,
                            };
                            emit_sync_file_batch(&app, file_batch_channel.as_ref(), &event);
                        }
                        if let Some(batch) = progress_state.flush_logs() {
                            capture_recurring_schedule_detail_entries(
                                &recurring_history_detail_entries_for_progress,
                                &batch,
                            );
                            log_manager.log_batch_entries(
                                batch,
                                Some(task_id.clone()),
                                Some(&app),
                            );
                        }
                        Err(anyhow::anyhow!(SYNC_CANCELLED_BY_USER_ERROR))
                    }
                };

                if let Some(history) = options.copy_history.clone() {
                    // 취소·실패해도 복사에 성공한 파일의 기록은 남긴다. 작업 목록을 읽고 기록 파일을
                    // 쓰는 블로킹 작업이므로 런타임 스레드 밖에서 하고, 끝날 때까지 기다린다.
                    let task_id_for_history = task_id.clone();
                    let state_for_history = state.clone();
                    if let Err(error) = tokio::task::spawn_blocking(move || {
                        persist_task_copy_history(&task_id_for_history, &history, &state_for_history)
                    })
                    .await
                    {
                        state.log_manager.log(
                            "warning",
                            &format!("Failed to save copy history: {error}"),
                            Some(task_id.clone()),
                        );
                    }
                }

                match &copy_result {
                    Ok(res) => {
                        let unit_system = state.runtime_config.read().await.settings.data_unit_system;
                        let msg = format!(
                            "Sync completed.\nCopied: {} files\nData transferred: {}",
                            format_number(res.files_copied),
                            format_bytes_with_unit(res.bytes_copied, unit_system)
                        );
                        state.log_manager.log_with_category(
                            "success",
                            &msg,
                            Some(task_id.clone()),
                            LogCategory::SyncCompleted,
                        );
                        // 실패·취소된 실행에는 남기지 않는다: 건너뛴 근거가 바뀌어 멈춘 실행일 수 있다.
                        if options.copy_history.is_some() && dry_run_plan.skipped_previously_copied > 0 {
                            state.log_manager.log(
                                "info",
                                &format!(
                                    "Skipped {} files already copied by this task",
                                    format_number(dry_run_plan.skipped_previously_copied as u64)
                                ),
                                Some(task_id.clone()),
                            );
                        }

                        let conflict_session_id = create_conflict_review_session(
                            ConflictReviewContext {
                                task_id: &task_id,
                                task_name: &task_name,
                                source_root: &source,
                                target_root: &target,
                                candidates: &target_newer_conflicts,
                                origin: sync_origin,
                            },
                            &state,
                            &app,
                        )
                        .await;
                        if conflict_session_id.is_some() && sync_origin == SyncOrigin::Watch {
                            maybe_notify_conflict_for_watch(&app, &task_name, target_newer_conflicts.len())
                                .await;
                        }

                        emit_sync_session_finished(
                            &app,
                            &SyncSessionFinishedEvent {
                                task_id: task_id.clone(),
                                origin: sync_event_origin_value,
                                status: "completed".to_string(),
                                files_copied: res.files_copied,
                                bytes_copied: res.bytes_copied,
                                errors: res.errors.clone(),
                                conflict_count: target_newer_conflicts.len(),
                                has_pending_conflicts: !target_newer_conflicts.is_empty(),
                                target_preflight: Some(target_preflight.clone()),
                                reason: None,
                            },
                        );

                        Ok(SyncExecutionResult {
                            sync_result: res.clone(),
                            conflict_session_id,
                            conflict_count: target_newer_conflicts.len(),
                            has_pending_conflicts: !target_newer_conflicts.is_empty(),
                            target_preflight: Some(target_preflight.clone()),
                            recurring_history_detail_entries: snapshot_recurring_schedule_detail_entries(
                                &recurring_history_detail_entries,
                            ),
                        })
                    }
                    Err(e) => {
                        let err_text = stale_aware_copy_error(
                            format!("{:#}", e),
                            prepared_dry_run_artifact.is_some(),
                        );
                        if err_text.contains("cancelled by user")
                            || err_text.contains(SYNC_CANCELLED_BY_USER_ERROR)
                        {
                            emit_sync_session_finished(
                                &app,
                                &SyncSessionFinishedEvent {
                                    task_id: task_id.clone(),
                                    origin: sync_event_origin_value,
                                    status: "cancelled".to_string(),
                                    files_copied: 0,
                                    bytes_copied: 0,
                                    errors: Vec::new(),
                                    conflict_count: 0,
                                    has_pending_conflicts: false,
                                    target_preflight: Some(target_preflight.clone()),
                                    reason: Some(SYNC_CANCELLED_BY_USER_ERROR.to_string()),
                                },
                            );
                            emit_task_log_with_recurring_detail(
                                &state.log_manager,
                                Some(&recurring_history_detail_entries),
                                "warning",
                                "Sync cancelled by user",
                                Some(task_id.clone()),
                                LogCategory::SyncError,
                                Some(&app),
                            );
                            Err(SyncExecutionFailure {
                                error_detail: SYNC_CANCELLED_BY_USER_ERROR.to_string(),
                                recurring_history_detail_entries: snapshot_recurring_schedule_detail_entries(
                                    &recurring_history_detail_entries,
                                ),
                            })
                        } else {
                            emit_sync_session_finished(
                                &app,
                                &SyncSessionFinishedEvent {
                                    task_id: task_id.clone(),
                                    origin: sync_event_origin_value,
                                    status: "failed".to_string(),
                                    files_copied: 0,
                                    bytes_copied: 0,
                                    errors: Vec::new(),
                                    conflict_count: 0,
                                    has_pending_conflicts: false,
                                    target_preflight: Some(target_preflight.clone()),
                                    reason: Some(err_text.clone()),
                                },
                            );
                            let msg = format!("Sync failed: {err_text}");
                            emit_task_log_with_recurring_detail(
                                &state.log_manager,
                                Some(&recurring_history_detail_entries),
                                "error",
                                &msg,
                                Some(task_id.clone()),
                                LogCategory::SyncError,
                                Some(&app),
                            );
                            Err(SyncExecutionFailure {
                                error_detail: err_text,
                                recurring_history_detail_entries: snapshot_recurring_schedule_detail_entries(
                                    &recurring_history_detail_entries,
                                ),
                            })
                        }
                    }
                }
            }
            .await;

            {
                let mut tokens = state.cancel_tokens.write().await;
                tokens.remove(&task_id_clone);
            }

            operation_result
        }
        .await;

        finish_runtime_producer(
            &producer_id,
            &target_key,
            sync_result.is_ok(),
            Some(&app),
            &state,
        )
        .await;

        sync_result
    }
    .await;

    let completion_reason = sync_result
        .as_ref()
        .err()
        .map(|error| error.error_detail.clone());
    release_task_operation(&task_id, &state).await;
    release_sync_slot(&task_id, &state).await;
    if sync_origin == SyncOrigin::Manual {
        emit_runtime_sync_state(
            &app,
            &task_id,
            false,
            sync_event_origin(sync_origin),
            completion_reason,
        );
    }
    sync_result
}

async fn runtime_sync_task(task_id: String, app: tauri::AppHandle, state: AppState) {
    let runtime_config = {
        let config = state.runtime_config.read().await;
        config.clone()
    };

    let task = runtime_find_watch_task(&runtime_config.tasks, &task_id).cloned();

    let Some(task) = task else {
        return;
    };

    if !is_runtime_watch_task_active(&task.id, &state).await {
        return;
    }

    match acquire_runtime_sync_slot(&task.id, &state).await {
        RuntimeSyncAcquireResult::Acquired => {}
        RuntimeSyncAcquireResult::AlreadySyncing => {
            let mut pending = state.runtime_pending_sync_tasks.write().await;
            pending.insert(task.id.clone());
            return;
        }
        RuntimeSyncAcquireResult::CapacityReached => {
            let enqueue_result = enqueue_runtime_sync_task(
                &task.id,
                &app,
                &state,
                Some("Waiting for available sync slot".to_string()),
            )
            .await;

            if enqueue_result == RuntimeSyncEnqueueResult::Enqueued {
                schedule_runtime_sync_dispatcher(app.clone(), state.clone());
            }
            return;
        }
    }

    emit_runtime_sync_state(
        &app,
        &task.id,
        true,
        sync_event_origin(SyncOrigin::Watch),
        None,
    );

    if let Err(error) = activate_task_path_access(&task.id, &state).await {
        state.log_manager.log(
            "error",
            &format!("Sandbox access failed: {error}"),
            Some(task.id.clone()),
        );
        emit_runtime_sync_state(
            &app,
            &task.id,
            false,
            sync_event_origin(SyncOrigin::Watch),
            Some(error),
        );
        schedule_runtime_sync_dispatcher(app, state);
        return;
    }

    let exclude_patterns = resolve_runtime_exclude_patterns(&task, &runtime_config.exclusion_sets);
    let save_rule = resolve_runtime_save_rule(&task, &runtime_config.save_rule_templates);
    let result = execute_sync_internal(SyncExecutionRequest {
        task_id: task.id.clone(),
        task_name: task.name.clone(),
        source: PathBuf::from(task.source.clone()),
        target: PathBuf::from(task.target.clone()),
        checksum_mode: task.checksum_mode,
        verify_after_copy: task.verify_after_copy,
        exclude_patterns,
        save_rule,
        app: app.clone(),
        state: state.clone(),
        sync_slot_pre_acquired: true,
        sync_origin: SyncOrigin::Watch,
        external_cancel_token: None,
        mcp_job_id: None,
        file_batch_channel: None,
        prepared_dry_run_artifact: None,
    })
    .await;

    if let Ok(exec_result) = &result {
        let auto_unmount_session_disabled =
            is_auto_unmount_session_disabled_internal(&task.id, &state).await;
        let effective_auto_unmount = task.auto_unmount && !auto_unmount_session_disabled;

        match decide_runtime_auto_unmount(
            effective_auto_unmount,
            exec_result.has_pending_conflicts,
            exec_result.sync_result.files_copied,
        ) {
            RuntimeAutoUnmountDecision::SkipDisabled => {
                if task.auto_unmount && auto_unmount_session_disabled {
                    state.log_manager.log_with_category(
                        "info",
                        "Auto unmount skipped for this session (user declined)",
                        Some(task.id.clone()),
                        LogCategory::Other,
                    );
                }
            }
            RuntimeAutoUnmountDecision::SkipDueConflicts => {
                state.log_manager.log_with_category(
                    "warning",
                    "Auto unmount skipped because conflict review is pending",
                    Some(task.id.clone()),
                    LogCategory::Other,
                );
            }
            RuntimeAutoUnmountDecision::RequestConfirmation => {
                state.log_manager.log_with_category(
                    "info",
                    "Auto unmount deferred: no files were copied, waiting for user confirmation",
                    Some(task.id.clone()),
                    LogCategory::Other,
                );
                emit_runtime_auto_unmount_request(
                    &app,
                    RuntimeAutoUnmountRequestEvent {
                        task_id: task.id.clone(),
                        task_name: task.name.clone(),
                        source: task.source.clone(),
                        extra_sources: runtime_task_extra_uuid_sources(&task),
                        files_copied: exec_result.sync_result.files_copied,
                        bytes_copied: exec_result.sync_result.bytes_copied,
                        reason: "zero-copy".to_string(),
                    },
                );
            }
            RuntimeAutoUnmountDecision::UnmountNow => {
                let extra_sources = runtime_task_extra_uuid_sources(&task);
                for source in std::iter::once(&task.source).chain(extra_sources.iter()) {
                    // 연결되지 않은 추가 소스는 건너뛴다.
                    let Ok(source_path) = resolve_path_with_uuid(source) else {
                        continue;
                    };
                    if let Err(err) = DiskMonitor::unmount_volume(&source_path) {
                        state.log_manager.log(
                            "warning",
                            &format!("Auto unmount failed: {}", err),
                            Some(task.id.clone()),
                        );
                    }
                }
            }
        }
    }

    let reason = result.err().map(|error| error.error_detail);
    emit_runtime_sync_state(
        &app,
        &task.id,
        false,
        sync_event_origin(SyncOrigin::Watch),
        reason,
    );

    let should_replay = take_runtime_pending_sync_task(&task.id, &state).await;
    if should_replay && is_runtime_watch_task_active(&task.id, &state).await {
        let replay_result = enqueue_runtime_sync_task(
            &task.id,
            &app,
            &state,
            Some("Replay once for watch events detected during sync".to_string()),
        )
        .await;
        if replay_result == RuntimeSyncEnqueueResult::Enqueued {
            schedule_runtime_sync_dispatcher(app.clone(), state.clone());
        }
    }

    schedule_runtime_sync_dispatcher(app, state);
}

async fn start_watch_internal(
    task_id: String,
    source_path: PathBuf,
    app: tauri::AppHandle,
    state: AppState,
    runtime_owned: bool,
) -> Result<PathBuf, String> {
    activate_task_path_access(&task_id, &state).await?;
    let multi_source_task = match load_sync_task_by_id(&task_id, &state).await {
        Ok(task) if !task.extra_sources.is_empty() => Some(task),
        Ok(_) => None,
        Err(error) if error.contains("Sync task not found:") => None,
        Err(error) => return Err(error),
    };
    // 여러 소스를 가진 작업은 연결된 소스만 감시한다. 연결된 첫 소스가 기본 감시 경로다 (ADR-0039).
    let (source_path, extra_paths) = match multi_source_task {
        Some(task) => {
            let mut connected =
                connected_source_paths(task_source_values(&task.source, &task.extra_sources));
            if connected.is_empty() {
                return Err(source_not_connected_error(&task.source));
            }
            let first = connected.remove(0);
            (first, connected)
        }
        None => (
            resolve_path_with_uuid(source_path.to_str().unwrap_or(""))
                .map_err(|e| e.to_string())?,
            Vec::new(),
        ),
    };

    // Validate inputs
    input_validation::validate_task_id(&task_id).map_err(|e| e.to_string())?;
    input_validation::validate_path_argument(source_path.to_str().unwrap_or(""))
        .map_err(|e| e.to_string())?;

    let task_id_clone = task_id.clone();
    let app_clone = app.clone();
    let state_clone = state.clone();

    let mut manager = state.watcher_manager.write().await;
    manager
        .start_watching_paths(
            task_id.clone(),
            source_path.clone(),
            extra_paths.clone(),
            move |event| {
                // 변경 감지 시 프론트엔드에 이벤트 전송
                let watch_event = WatchEvent::from_notify_event(task_id_clone.clone(), &event);
                let _ = app_clone.emit("watch-event", &watch_event);

                if runtime_owned {
                    let app_for_sync = app_clone.clone();
                    let state_for_sync = state_clone.clone();
                    let task_id_for_sync = task_id_clone.clone();
                    tauri::async_runtime::spawn(async move {
                        let enqueue_result = enqueue_runtime_sync_task(
                            &task_id_for_sync,
                            &app_for_sync,
                            &state_for_sync,
                            Some("Triggered by watch event".to_string()),
                        )
                        .await;

                        if enqueue_result == RuntimeSyncEnqueueResult::Enqueued {
                            schedule_runtime_sync_dispatcher(app_for_sync, state_for_sync);
                        }
                    });
                }
            },
        )
        .map_err(|e| format!("{}:{}", error_codes::ERR_WATCH_START_FAILED, e))?;

    let watched = std::iter::once(&source_path)
        .chain(extra_paths.iter())
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>()
        .join(", ");
    state.log_manager.log_with_category(
        "info",
        &format!("Watch started: {watched}"),
        Some(task_id),
        LogCategory::WatchStarted,
    );

    Ok(source_path)
}

fn task_source_values<'a>(
    source: &'a str,
    extra_sources: &'a [config_store::ExtraSourceRecord],
) -> impl Iterator<Item = &'a str> {
    std::iter::once(source).chain(extra_sources.iter().map(|extra| extra.source.as_str()))
}

/// 소스 설정 값들 중 지금 연결된 경로들 (작업 내 순서 유지).
fn connected_source_paths<'a>(sources: impl Iterator<Item = &'a str>) -> Vec<PathBuf> {
    sources
        .filter_map(|source| resolve_extra_source_path(source).ok().flatten())
        .collect()
}

async fn reconcile_runtime_watchers(app: tauri::AppHandle, state: AppState) -> Result<(), String> {
    let runtime_config = {
        let config = state.runtime_config.read().await;
        config.clone()
    };

    // Validate payload before applying runtime changes.
    validate_runtime_tasks(&runtime_config.tasks)?;
    for set in &runtime_config.exclusion_sets {
        input_validation::validate_exclude_patterns(&set.patterns).map_err(|e| e.to_string())?;
    }

    let desired = runtime_desired_watch_sources(&runtime_config.tasks);

    let watching_now: HashSet<String> = {
        let manager = state.watcher_manager.read().await;
        manager.get_watching_tasks().into_iter().collect()
    };
    let watching_source_paths = {
        let manager = state.watcher_manager.read().await;
        manager.get_watching_task_sources()
    };

    let managed_sources = {
        let sources = state.runtime_watch_sources.read().await;
        sources.clone()
    };
    let allow_restarted_watch_bootstrap = state
        .runtime_initial_watch_bootstrapped
        .load(Ordering::SeqCst);
    let mut restart_task_ids = runtime_watch_restart_task_ids(
        &desired,
        &managed_sources,
        &watching_now,
        &watching_source_paths,
    );
    // 여러 소스를 가진 작업은 카드가 꽂히거나 빠지면 감시 경로를 다시 잡는다 (ADR-0039).
    let watching_extra_paths = {
        let manager = state.watcher_manager.read().await;
        manager.get_watching_task_extra_paths()
    };
    for task in runtime_config
        .tasks
        .iter()
        .filter(|task| task.watch_mode && !task.extra_sources.is_empty())
    {
        if restart_task_ids.contains(&task.id) || !watching_now.contains(&task.id) {
            continue;
        }
        let connected: Vec<String> = connected_source_paths(
            std::iter::once(task.source.as_str())
                .chain(task.extra_sources.iter().map(String::as_str)),
        )
        .into_iter()
        .map(|path| path.to_string_lossy().to_string())
        .collect();
        let watched: Vec<String> = watching_source_paths
            .get(&task.id)
            .into_iter()
            .cloned()
            .chain(
                watching_extra_paths
                    .get(&task.id)
                    .cloned()
                    .unwrap_or_default(),
            )
            .collect();
        if watched != connected {
            restart_task_ids.push(task.id.clone());
        }
    }
    let mut restarted_watch_task_ids = Vec::new();

    // Start or restart desired watchers.
    for task_id in restart_task_ids {
        let Some(source) = desired.get(&task_id) else {
            continue;
        };
        match start_watch_internal(
            task_id.clone(),
            PathBuf::from(source),
            app.clone(),
            state.clone(),
            true,
        )
        .await
        {
            Ok(_) => {
                {
                    let mut sources = state.runtime_watch_sources.write().await;
                    sources.insert(task_id.clone(), source.clone());
                }
                if allow_restarted_watch_bootstrap {
                    restarted_watch_task_ids.push(task_id.clone());
                }
                emit_runtime_watch_state(&app, &task_id, true, None);
            }
            Err(err) => {
                {
                    let mut sources = state.runtime_watch_sources.write().await;
                    sources.remove(&task_id);
                }
                emit_runtime_watch_state(&app, &task_id, false, Some(err));
            }
        }
    }

    if allow_restarted_watch_bootstrap && {
        let enqueued_task_ids =
            enqueue_runtime_watch_bootstrap_tasks(&restarted_watch_task_ids, &state).await;
        if enqueued_task_ids.is_empty() {
            false
        } else {
            emit_runtime_watch_bootstrap_queue_state(
                &enqueued_task_ids,
                "Initial sync after watch activation",
                &app,
            );
            true
        }
    } {
        schedule_runtime_sync_dispatcher(app.clone(), state.clone());
    }

    // Stop watchers no longer managed by runtime config.
    for task_id in managed_sources.keys() {
        if desired.contains_key(task_id) {
            continue;
        }

        let stop_result = {
            let mut manager = state.watcher_manager.write().await;
            manager
                .stop_watching(task_id)
                .map_err(|e| format!("{}:{}", error_codes::ERR_WATCH_STOP_FAILED, e))
        };

        match stop_result {
            Ok(()) => {
                state.log_manager.log_with_category(
                    "info",
                    "Watch stopped",
                    Some(task_id.clone()),
                    LogCategory::WatchStopped,
                );
                {
                    let mut sources = state.runtime_watch_sources.write().await;
                    sources.remove(task_id);
                }
                {
                    remove_runtime_sync_task_state(task_id, &state).await;
                }
                emit_runtime_sync_queue_state(
                    &app,
                    task_id,
                    false,
                    Some("Watch task removed".to_string()),
                );
                emit_runtime_watch_state(&app, task_id, false, None);
            }
            Err(err) => {
                emit_runtime_watch_state(&app, task_id, true, Some(err));
            }
        }
    }

    Ok(())
}

async fn enqueue_initial_runtime_watch_syncs(app: tauri::AppHandle, state: AppState) {
    let runtime_config = {
        let config = state.runtime_config.read().await;
        config.clone()
    };

    let enqueued_task_ids = enqueue_runtime_watch_bootstrap_tasks(
        &runtime_watch_bootstrap_task_ids(&runtime_config.tasks),
        &state,
    )
    .await;

    if !enqueued_task_ids.is_empty() {
        emit_runtime_watch_bootstrap_queue_state(
            &enqueued_task_ids,
            "Initial sync after runtime initialization",
            &app,
        );
        schedule_runtime_sync_dispatcher(app, state);
    }
}

#[tauri::command]
async fn get_app_config_dir(state: tauri::State<'_, AppState>) -> Result<String, String> {
    let config_dir = state.config_store.config_dir().to_path_buf();
    tokio::fs::create_dir_all(&config_dir)
        .await
        .map_err(|e| e.to_string())?;
    Ok(config_dir.to_string_lossy().to_string())
}

#[tauri::command]
async fn join_paths(path1: String, path2: String) -> Result<String, String> {
    use std::path::Path;
    let p1 = Path::new(&path1);
    let p2 = Path::new(&path2);
    p1.join(p2)
        .to_str()
        .ok_or_else(|| "Invalid path".to_string())
        .map(|s| s.to_string())
}

#[tauri::command]
fn greet(name: &str) -> String {
    format!("Hello, {name}! You've been greeted from Rust!")
}

#[tauri::command]
fn get_app_version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

#[tauri::command]
#[allow(dead_code)]
async fn get_app_data_dir(app: tauri::AppHandle) -> Result<String, String> {
    config_store::app_support_dir_for_app(&app)
        .map(|p| p.to_string_lossy().to_string())
        .map_err(config_store_error_to_string)
}

#[tauri::command]
async fn get_settings(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
) -> Result<SettingsEnvelope, String> {
    let settings = current_settings_snapshot(&app, state.inner()).await?;
    Ok(SettingsEnvelope { settings })
}

#[tauri::command]
async fn get_mcp_stdio_config_example(
    state: tauri::State<'_, AppState>,
) -> Result<McpStdioConfigExample, String> {
    let command = std::env::current_exe()
        .map_err(|error| format!("Failed to resolve current executable path: {error}"))?;
    let auth_token = current_mcp_auth_token(state.inner())?;
    Ok(build_mcp_stdio_config_example(command, auth_token))
}

#[tauri::command]
async fn regenerate_mcp_auth_token(
    state: tauri::State<'_, AppState>,
) -> Result<McpStdioConfigExample, String> {
    let command = std::env::current_exe()
        .map_err(|error| format!("Failed to resolve current executable path: {error}"))?;
    let settings = state
        .config_store
        .regenerate_mcp_auth_token()
        .map_err(config_store_error_to_string)?;
    let auth_token = settings.mcp_auth_token.ok_or_else(|| {
        "Failed to regenerate MCP auth token. Try again from SyncWatcher Settings.".to_string()
    })?;
    Ok(build_mcp_stdio_config_example(command, auth_token))
}

#[tauri::command]
async fn get_distribution_info(app: tauri::AppHandle) -> Result<DistributionInfo, String> {
    Ok(distribution::distribution_info(
        &app,
        security_scoped::legacy_import_available(&app),
    ))
}

#[tauri::command]
async fn get_supporter_status(app: tauri::AppHandle) -> Result<supporter::SupporterStatus, String> {
    supporter::get_supporter_status_for_app(app).await
}

#[tauri::command]
async fn refresh_supporter_status(
    app: tauri::AppHandle,
) -> Result<supporter::SupporterStatus, String> {
    supporter::refresh_supporter_status_for_app(app).await
}

#[tauri::command]
async fn get_owner_license_debug_snapshot(
    app: tauri::AppHandle,
) -> Result<OwnerLicenseDebugSnapshot, String> {
    let access = owner_license_debug_access_for_app(&app)?;
    let app_support_dir =
        config_store::app_support_dir_for_app(&app).map_err(config_store_error_to_string)?;
    let distribution =
        distribution::distribution_info(&app, security_scoped::legacy_import_available(&app));
    let cached_supporter_status = supporter::get_supporter_status_for_app(app.clone()).await?;
    let cached_license_status = license_validation::get_license_status(app.clone()).await?;
    let license_state_path = license_validation::debug_license_state_path(&app)?;
    let cached_license_state = license_validation::debug_load_license_state(&app);
    let refresh_supporter_status =
        match supporter::refresh_supporter_status_for_app(app.clone()).await {
            Ok(status) => OwnerLicenseRefreshSnapshot {
                ok: true,
                status: Some(status),
                error: None,
            },
            Err(error) => OwnerLicenseRefreshSnapshot {
                ok: false,
                status: None,
                error: Some(error),
            },
        };

    Ok(OwnerLicenseDebugSnapshot {
        app_support_dir: app_support_dir.to_string_lossy().into_owned(),
        marker_path: access.marker_path.to_string_lossy().into_owned(),
        license_state_path: license_state_path.to_string_lossy().into_owned(),
        distribution,
        cached_supporter_status,
        cached_license_status,
        cached_license_state,
        refresh_supporter_status,
    })
}

#[tauri::command]
async fn purchase_lifetime_supporter(
    app: tauri::AppHandle,
) -> Result<supporter::SupporterPurchaseResponse, String> {
    supporter::purchase_supporter_for_app(app).await
}

#[tauri::command]
async fn restore_lifetime_supporter(
    app: tauri::AppHandle,
) -> Result<supporter::SupporterPurchaseResponse, String> {
    supporter::restore_supporter_for_app(app).await
}

#[tauri::command]
async fn capture_path_access(
    app: tauri::AppHandle,
    path: String,
) -> Result<CapturedPathAccess, String> {
    security_scoped::capture_path_access(&app, path)
}

#[tauri::command]
async fn capture_network_mount(path: String) -> Result<Option<NetworkMountCapturePayload>, String> {
    network_mount::capture_from_path(&path)
}

#[tauri::command]
async fn import_legacy_channel_data(app: tauri::AppHandle) -> Result<LegacyImportStatus, String> {
    let result = security_scoped::import_legacy_channel_data(&app)?;
    if result.imported {
        emit_config_store_changed(&app, &["settings", "syncTasks", "exclusionSets"]);
        let state = app.state::<AppState>();
        let _ = apply_canonical_config_to_runtime(app.clone(), state.inner().clone()).await?;
    }
    Ok(result)
}

#[tauri::command]
async fn check_for_app_update(
    webview: tauri::Webview,
    channel: Option<config_store::UpdateChannel>,
) -> Result<Option<app_update::AppUpdateMetadata>, String> {
    app_update::check_for_app_update(webview, channel.unwrap_or_default()).await
}

#[tauri::command]
async fn check_app_store_update(
    app: tauri::AppHandle,
) -> Result<AppStoreUpdateCheckResult, String> {
    Ok(distribution::check_app_store_update(&app).await)
}

#[tauri::command]
async fn set_launch_at_login(
    enabled: bool,
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
) -> Result<SettingsEnvelope, String> {
    if enabled {
        app.autolaunch()
            .enable()
            .map_err(|error| format!("Failed to enable launch at login: {error}"))?;
    } else {
        app.autolaunch()
            .disable()
            .map_err(|error| format!("Failed to disable launch at login: {error}"))?;
    }

    let settings = current_settings_snapshot(&app, state.inner()).await?;
    Ok(SettingsEnvelope { settings })
}

#[tauri::command]
async fn update_settings(
    updates: UpdateSettingsPayload,
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
) -> Result<SettingsEnvelope, String> {
    let mut settings = state
        .config_store
        .load_settings()
        .map_err(config_store_error_to_string)?;
    updates.apply_to(&mut settings);
    validate_settings_record(&settings)?;
    state
        .config_store
        .save_settings(&settings)
        .map_err(config_store_error_to_string)?;
    emit_config_store_changed(&app, &["settings"]);
    let _ = apply_canonical_config_to_runtime(app.clone(), state.inner().clone()).await?;
    sync_control_plane_listener(app.clone(), state.inner().clone(), settings.mcp_enabled).await?;
    let settings = current_settings_snapshot(&app, state.inner()).await?;
    Ok(SettingsEnvelope { settings })
}

#[tauri::command]
async fn reset_settings(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
) -> Result<SettingsEnvelope, String> {
    app.autolaunch()
        .disable()
        .map_err(|error| format!("Failed to disable launch at login: {error}"))?;
    state
        .config_store
        .reset_settings()
        .map_err(config_store_error_to_string)?;
    emit_config_store_changed(&app, &["settings"]);
    let _ = apply_canonical_config_to_runtime(app.clone(), state.inner().clone()).await?;
    sync_control_plane_listener(app.clone(), state.inner().clone(), false).await?;
    let settings = current_settings_snapshot(&app, state.inner()).await?;
    Ok(SettingsEnvelope { settings })
}

#[tauri::command]
async fn list_exclusion_sets(
    state: tauri::State<'_, AppState>,
) -> Result<ExclusionSetsEnvelope, String> {
    let sets = state
        .config_store
        .load_exclusion_sets()
        .map_err(config_store_error_to_string)?;
    Ok(ExclusionSetsEnvelope { sets })
}

#[tauri::command]
async fn create_exclusion_set(
    set: ExclusionSetRecord,
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
) -> Result<ExclusionSetEnvelope, String> {
    input_validation::validate_task_id(&set.id).map_err(|e| e.to_string())?;
    input_validation::validate_exclude_patterns(&set.patterns).map_err(|e| e.to_string())?;

    let mut sets = state
        .config_store
        .load_exclusion_sets()
        .map_err(config_store_error_to_string)?;
    if sets.iter().any(|candidate| candidate.id == set.id) {
        return Err(format!("Exclusion set already exists: {}", set.id));
    }
    sets.push(set.clone());
    validate_exclusion_sets(&sets).map_err(config_store_error_to_string)?;
    state
        .config_store
        .save_exclusion_sets(&sets)
        .map_err(config_store_error_to_string)?;
    emit_config_store_changed(&app, &["exclusionSets"]);
    let _ = apply_canonical_config_to_runtime(app.clone(), state.inner().clone()).await?;
    Ok(ExclusionSetEnvelope { set })
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExclusionSetUpdatePayload {
    name: Option<String>,
    patterns: Option<Vec<String>>,
}

#[tauri::command]
async fn update_exclusion_set(
    id: String,
    updates: ExclusionSetUpdatePayload,
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
) -> Result<ExclusionSetEnvelope, String> {
    input_validation::validate_task_id(&id).map_err(|e| e.to_string())?;
    if let Some(patterns) = &updates.patterns {
        input_validation::validate_exclude_patterns(patterns).map_err(|e| e.to_string())?;
    }

    let mut sets = state
        .config_store
        .load_exclusion_sets()
        .map_err(config_store_error_to_string)?;
    let Some(existing_index) = sets.iter().position(|set| set.id == id) else {
        return Err(format!("Exclusion set not found: {id}"));
    };
    let mut set = sets[existing_index].clone();
    if let Some(name) = updates.name {
        set.name = name;
    }
    if let Some(patterns) = updates.patterns {
        set.patterns = patterns;
    }
    sets[existing_index] = set.clone();
    validate_exclusion_sets(&sets).map_err(config_store_error_to_string)?;
    state
        .config_store
        .save_exclusion_sets(&sets)
        .map_err(config_store_error_to_string)?;
    emit_config_store_changed(&app, &["exclusionSets"]);
    let _ = apply_canonical_config_to_runtime(app.clone(), state.inner().clone()).await?;
    Ok(ExclusionSetEnvelope { set })
}

#[tauri::command]
async fn delete_exclusion_set(
    id: String,
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
) -> Result<DeleteResultEnvelope, String> {
    input_validation::validate_task_id(&id).map_err(|e| e.to_string())?;
    let mut sets = state
        .config_store
        .load_exclusion_sets()
        .map_err(config_store_error_to_string)?;
    let before_len = sets.len();
    sets.retain(|set| set.id != id);
    let deleted = sets.len() != before_len;
    if deleted {
        state
            .config_store
            .save_exclusion_sets(&sets)
            .map_err(config_store_error_to_string)?;
        emit_config_store_changed(&app, &["exclusionSets"]);
        let _ = apply_canonical_config_to_runtime(app.clone(), state.inner().clone()).await?;
    }
    Ok(DeleteResultEnvelope { deleted })
}

#[tauri::command]
async fn list_save_rule_templates(
    state: tauri::State<'_, AppState>,
) -> Result<SaveRuleTemplatesEnvelope, String> {
    let templates = state
        .config_store
        .load_save_rule_templates()
        .map_err(config_store_error_to_string)?;
    Ok(SaveRuleTemplatesEnvelope { templates })
}

#[tauri::command]
async fn create_save_rule_template(
    template: SaveRuleTemplateRecord,
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
) -> Result<SaveRuleTemplateEnvelope, String> {
    input_validation::validate_task_id(&template.id).map_err(|e| e.to_string())?;
    let mut template = save_rules::normalize_template(template);
    template.built_in = false;
    save_rules::validate_template(&template)?;

    let mut templates = state
        .config_store
        .load_save_rule_templates()
        .map_err(config_store_error_to_string)?;
    if templates
        .iter()
        .any(|candidate| candidate.id == template.id)
    {
        return Err(format!(
            "Save rule template already exists: {}",
            template.id
        ));
    }
    templates.push(template.clone());
    validate_save_rule_templates(&templates).map_err(config_store_error_to_string)?;
    state
        .config_store
        .save_save_rule_templates(&templates)
        .map_err(config_store_error_to_string)?;
    emit_config_store_changed(&app, &["saveRuleTemplates"]);
    let _ = apply_canonical_config_to_runtime(app.clone(), state.inner().clone()).await?;
    Ok(SaveRuleTemplateEnvelope { template })
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct SaveRuleTemplateUpdatePayload {
    name: Option<String>,
    description: Option<String>,
    date_source: Option<save_rules::DateSource>,
    video_timestamp: Option<save_rules::VideoTimestampMode>,
    category_names: Option<save_rules::CategoryNames>,
    rules: Option<Vec<save_rules::SaveRule>>,
}

#[tauri::command]
async fn update_save_rule_template(
    id: String,
    updates: SaveRuleTemplateUpdatePayload,
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
) -> Result<SaveRuleTemplateEnvelope, String> {
    input_validation::validate_task_id(&id).map_err(|e| e.to_string())?;
    let mut templates = state
        .config_store
        .load_save_rule_templates()
        .map_err(config_store_error_to_string)?;
    let Some(existing_index) = templates.iter().position(|template| template.id == id) else {
        return Err(format!("Save rule template not found: {id}"));
    };
    let mut template = templates[existing_index].clone();
    if let Some(name) = updates.name {
        template.name = name;
    }
    if let Some(description) = updates.description {
        template.description = description;
    }
    if let Some(date_source) = updates.date_source {
        template.date_source = date_source;
    }
    if let Some(video_timestamp) = updates.video_timestamp {
        template.video_timestamp = video_timestamp;
    }
    if let Some(category_names) = updates.category_names {
        template.category_names = category_names;
    }
    if let Some(rules) = updates.rules {
        template.rules = rules;
    }
    let template = save_rules::normalize_template(template);
    save_rules::validate_template(&template)?;
    templates[existing_index] = template.clone();
    validate_save_rule_templates(&templates).map_err(config_store_error_to_string)?;
    state
        .config_store
        .save_save_rule_templates(&templates)
        .map_err(config_store_error_to_string)?;
    emit_config_store_changed(&app, &["saveRuleTemplates"]);
    let _ = apply_canonical_config_to_runtime(app.clone(), state.inner().clone()).await?;
    Ok(SaveRuleTemplateEnvelope { template })
}

#[tauri::command]
async fn delete_save_rule_template(
    id: String,
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
) -> Result<DeleteResultEnvelope, String> {
    input_validation::validate_task_id(&id).map_err(|e| e.to_string())?;
    let tasks = state
        .config_store
        .load_tasks()
        .map_err(config_store_error_to_string)?;
    if let Some(task) = tasks
        .iter()
        .find(|task| task.save_rule_id.as_deref() == Some(id.as_str()))
    {
        return Err(format!(
            "Save rule template '{id}' is still used by task '{}'",
            task.name
        ));
    }
    let mut templates = state
        .config_store
        .load_save_rule_templates()
        .map_err(config_store_error_to_string)?;
    let before_len = templates.len();
    templates.retain(|template| template.id != id);
    let deleted = templates.len() != before_len;
    if deleted {
        state
            .config_store
            .save_save_rule_templates(&templates)
            .map_err(config_store_error_to_string)?;
        emit_config_store_changed(&app, &["saveRuleTemplates"]);
        let _ = apply_canonical_config_to_runtime(app.clone(), state.inner().clone()).await?;
    }
    Ok(DeleteResultEnvelope { deleted })
}

/// 기본 제공 템플릿을 원래 내용으로 되돌리고(없으면 추가), 사용자 템플릿은 그대로 둔다.
#[tauri::command]
async fn reset_save_rule_templates(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
) -> Result<SaveRuleTemplatesEnvelope, String> {
    let existing = state
        .config_store
        .load_save_rule_templates()
        .map_err(config_store_error_to_string)?;
    let mut templates = save_rules::built_in_templates();
    templates.extend(existing.into_iter().filter(|template| !template.built_in));
    validate_save_rule_templates(&templates).map_err(config_store_error_to_string)?;
    state
        .config_store
        .save_save_rule_templates(&templates)
        .map_err(config_store_error_to_string)?;
    emit_config_store_changed(&app, &["saveRuleTemplates"]);
    let _ = apply_canonical_config_to_runtime(app.clone(), state.inner().clone()).await?;
    Ok(SaveRuleTemplatesEnvelope { templates })
}

/// 고정 샘플 파일로 템플릿 결과를 미리 보여준다. 저장하지 않은 템플릿도 받을 수 있다.
#[tauri::command]
async fn preview_save_rule_template(
    template: SaveRuleTemplateRecord,
) -> Result<Vec<SaveRulePreviewEntry>, String> {
    let template = save_rules::normalize_template(template);
    save_rules::preview_template(&template)
}

fn validate_proxy_layout_root(root: &str) -> Result<PathBuf, String> {
    input_validation::validate_path_argument(root).map_err(|e| e.to_string())?;
    let root = PathBuf::from(root);
    if !root.is_absolute() {
        return Err("Folder path must be absolute".to_string());
    }
    Ok(root)
}

/// 선택한 폴더의 하위까지 훑어 프록시 이동 계획을 만든다. 파일은 바꾸지 않는다 (ADR-0043).
#[tauri::command]
async fn preview_proxy_layout(
    root: String,
    naming: proxy_layout::ProxyNaming,
) -> Result<proxy_layout::ProxyLayoutPlan, String> {
    let root = validate_proxy_layout_root(&root)?;
    tokio::task::spawn_blocking(move || proxy_layout::plan(&root, naming))
        .await
        .map_err(|e| format!("Proxy scan failed: {e}"))?
}

/// 미리보기에서 확인한 이동만 실행한다 (ADR-0043).
#[tauri::command]
async fn apply_proxy_layout(
    root: String,
    naming: proxy_layout::ProxyNaming,
    moves: Vec<proxy_layout::ProxyMove>,
    state: tauri::State<'_, AppState>,
) -> Result<proxy_layout::ProxyLayoutResult, String> {
    let root = validate_proxy_layout_root(&root)?;
    if !state.active_task_operations.read().await.is_empty() {
        return Err("PROXY_LAYOUT_SYNC_ACTIVE".to_string());
    }
    let result = tokio::task::spawn_blocking(move || proxy_layout::apply(&root, naming, &moves))
        .await
        .map_err(|e| format!("Proxy move failed: {e}"))??;
    state.log_manager.log_with_category(
        if result.failures.is_empty() {
            "info"
        } else {
            "warning"
        },
        &format!(
            "Proxy layout applied: moved={}, changed_since_preview={}, failures={}",
            result.moved,
            result.changed_since_preview,
            result.failures.len()
        ),
        None,
        LogCategory::Other,
    );
    Ok(result)
}

#[tauri::command]
async fn reset_exclusion_sets(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
) -> Result<ExclusionSetsEnvelope, String> {
    let sets = default_exclusion_set_records();
    validate_exclusion_sets(&sets).map_err(config_store_error_to_string)?;
    state
        .config_store
        .save_exclusion_sets(&sets)
        .map_err(config_store_error_to_string)?;
    emit_config_store_changed(&app, &["exclusionSets"]);
    let _ = apply_canonical_config_to_runtime(app.clone(), state.inner().clone()).await?;
    Ok(ExclusionSetsEnvelope { sets })
}

#[tauri::command]
async fn read_yaml_file(path: String, state: tauri::State<'_, AppState>) -> Result<String, String> {
    let (_, path) = validate_legacy_config_store_file_path(Path::new(&path), &state.config_store)?;
    tokio::fs::read_to_string(&path)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn write_yaml_file(
    path: String,
    content: String,
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
) -> Result<(), String> {
    let (_, path) = validate_legacy_config_store_file_path(Path::new(&path), &state.config_store)?;
    tokio::fs::write(&path, content)
        .await
        .map_err(|e| e.to_string())?;

    apply_config_write_side_effects(&path, app, state.inner().clone()).await
}

#[tauri::command]
async fn read_config_store_file(
    scope: String,
    state: tauri::State<'_, AppState>,
) -> Result<String, String> {
    let scope = ConfigStoreFileScope::parse(&scope)?;
    let path = scope.file_path(&state.config_store);
    match tokio::fs::read_to_string(&path).await {
        Ok(content) => Ok(content),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(error) => Err(error.to_string()),
    }
}

#[tauri::command]
async fn repair_config_store_file(
    scope: String,
    content: String,
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
) -> Result<(), String> {
    let scope = ConfigStoreFileScope::parse(&scope)?;
    validate_repaired_config_store_file(scope, &content)?;
    let content = canonicalize_repaired_config_store_file(scope, &content)?;

    let path = scope.file_path(&state.config_store);
    state
        .config_store
        .write_raw_file_at_path(&path, content.as_bytes())
        .map_err(config_store_error_to_string)?;

    emit_config_store_changed(&app, &[scope.event_scope()]);
    let _ = apply_canonical_config_to_runtime(app.clone(), state.inner().clone()).await?;

    if scope == ConfigStoreFileScope::Settings {
        let settings = state
            .config_store
            .load_settings()
            .map_err(config_store_error_to_string)?;
        sync_control_plane_listener(app.clone(), state.inner().clone(), settings.mcp_enabled)
            .await?;
    }

    Ok(())
}

struct DryRunRequest<'a> {
    app: Option<AppHandle>,
    diff_batch_channel: Option<Channel<DryRunDiffBatchEvent>>,
    task_id: String,
    source: PathBuf,
    target: PathBuf,
    checksum_mode: bool,
    exclude_patterns: Vec<String>,
    save_rule: Option<SaveRuleTemplateRecord>,
    state: &'a AppState,
    external_cancel_token: Option<CancellationToken>,
    mcp_job_id: Option<String>,
}

async fn sync_dry_run_internal(context: DryRunRequest<'_>) -> Result<DryRunResult, String> {
    let DryRunRequest {
        app,
        diff_batch_channel,
        task_id,
        source,
        target,
        checksum_mode,
        exclude_patterns,
        save_rule,
        state,
        external_cancel_token,
        mcp_job_id,
    } = context;
    try_acquire_task_operation(&task_id, TaskOperationKind::DryRun, state).await?;
    clear_dry_run_artifact(&task_id, state).await;
    let requested_source = source.to_string_lossy().to_string();
    let requested_target = target.to_string_lossy().to_string();

    let result: Result<DryRunResult, String> = async {
        maybe_activate_task_path_access(&task_id, state).await?;
        let (run_sources, target) =
            resolve_task_run_paths(&task_id, &source, &target, false, state).await?;
        let source = run_sources.primary.clone();
        ensure_non_overlapping_paths(&source, &target)?;
        log_skipped_sources(&task_id, &run_sources, state);
        let source_position = run_sources.primary_position;
        let extra_sources = run_sources.extras;

        input_validation::validate_task_id(&task_id).map_err(|e| e.to_string())?;
        input_validation::validate_path_argument(source.to_str().unwrap_or(""))
            .map_err(|e| e.to_string())?;
        input_validation::validate_path_argument(target.to_str().unwrap_or(""))
            .map_err(|e| e.to_string())?;
        input_validation::validate_exclude_patterns(&exclude_patterns).map_err(|e| e.to_string())?;
        let target_preflight = preflight_target_path(&target, false).await?;

        {
            let mut running = state.dry_running_tasks.write().await;
            running.insert(task_id.clone());
        }
        if let Some(app_handle) = app.as_ref() {
            emit_runtime_dry_run_state(
                app_handle,
                &task_id,
                true,
                Some("Dry run started".to_string()),
            );
        }

        state
            .log_manager
            .log("info", "Dry run started", Some(task_id.clone()));
        if target_preflight.kind == TargetPreflightKind::WillCreateDirectory {
            state.log_manager.log(
                "warning",
                &format!(
                    "Target directory does not exist yet; dry run is previewing an empty target: {}",
                    target_preflight.path
                ),
                Some(task_id.clone()),
            );
        }

        let engine = SyncEngine::new(source.clone(), target.clone())
            .with_source_position(source_position)
            .with_extra_sources(extra_sources.clone());
        let options = SyncOptions {
            checksum_mode,
            preserve_permissions: true,
            preserve_times: true,
            verify_after_copy: false,
            exclude_patterns,
            save_rule,
            copy_history: load_task_copy_history(&task_id, &requested_target, &target, state),
        };

        let cancel_token = CancellationToken::new();
        if let Some(external_cancel_token) = external_cancel_token {
            let forward_cancel = cancel_token.clone();
            tauri::async_runtime::spawn(async move {
                external_cancel_token.cancelled().await;
                forward_cancel.cancel();
            });
        }

        {
            let mut tokens = state.dry_run_cancel_tokens.write().await;
            tokens.insert(task_id.clone(), cancel_token.clone());
        }

        let live_state = DryRunLiveState::new();
        let progress_target_preflight = target_preflight.clone();
        let diff_target_preflight = target_preflight.clone();
        let diff_batch_channel_for_progress = diff_batch_channel.clone();

        let progress_state = live_state.clone();
        let progress_app = app.clone();
        let progress_jobs = state.mcp_jobs.clone();
        let progress_job_id = mcp_job_id.clone();
        let progress_task_id = task_id.clone();
        let progress_emit = move |progress: DryRunProgress| {
            let now = Instant::now();
            let (maybe_progress, maybe_batch) = progress_state.record_progress(progress.clone(), now);

            if let Some((diffs, batch_progress)) = maybe_batch {
                if let Some(app_handle) = progress_app.as_ref() {
                    let event = DryRunDiffBatchEvent {
                        task_id: progress_task_id.clone(),
                        phase: batch_progress.phase,
                        message: batch_progress.message.clone(),
                        summary: batch_progress.summary.clone(),
                        diffs,
                        target_preflight: Some(progress_target_preflight.clone()),
                    };
                    emit_dry_run_diff_batch(
                        app_handle,
                        diff_batch_channel_for_progress.as_ref(),
                        &event,
                    );
                }

                if let Some(job_id) = progress_job_id.as_deref() {
                    progress_jobs.try_update_progress(
                        job_id,
                        mcp_progress_from_dry_run(&batch_progress),
                        unix_now_ms(),
                    );
                }
            }

            if let Some(emitted_progress) = maybe_progress {
                if let Some(app_handle) = progress_app.as_ref() {
                    let event = dry_run_progress_event(&progress_task_id, &emitted_progress);
                    emit_dry_run_progress(app_handle, &event);
                }

                if let Some(job_id) = progress_job_id.as_deref() {
                    progress_jobs.try_update_progress(
                        job_id,
                        mcp_progress_from_dry_run(&emitted_progress),
                        unix_now_ms(),
                    );
                }
            }
        };

        let diff_state = live_state.clone();
        let diff_app = app.clone();
        let diff_batch_channel_for_diff = diff_batch_channel.clone();
        let diff_jobs = state.mcp_jobs.clone();
        let diff_job_id = mcp_job_id.clone();
        let diff_task_id = task_id.clone();
        let diff_emit = move |diff: FileDiff, progress: DryRunProgress| {
            let now = Instant::now();
            if let Some((diffs, batch_progress)) = diff_state.record_diff(diff, progress, now) {
                if let Some(app_handle) = diff_app.as_ref() {
                    let event = DryRunDiffBatchEvent {
                        task_id: diff_task_id.clone(),
                        phase: batch_progress.phase,
                        message: batch_progress.message.clone(),
                        summary: batch_progress.summary.clone(),
                        diffs,
                        target_preflight: Some(diff_target_preflight.clone()),
                    };
                    emit_dry_run_diff_batch(
                        app_handle,
                        diff_batch_channel_for_diff.as_ref(),
                        &event,
                    );
                }

                if let Some(job_id) = diff_job_id.as_deref() {
                    diff_jobs.try_update_progress(
                        job_id,
                        mcp_progress_from_dry_run(&batch_progress),
                        unix_now_ms(),
                    );
                }
            }
        };

        let result = engine
            .dry_run_with_progress_and_conflicts(
                &options,
                cancel_token.clone(),
                progress_emit,
                diff_emit,
            )
            .await
            .map_err(|e| format!("{:#}", e));

        {
            let mut tokens = state.dry_run_cancel_tokens.write().await;
            tokens.remove(&task_id);
        }

        let (result, target_newer_conflicts) = match result {
            Ok(result) => result,
            Err(err) => {
                if let Some(final_progress) = live_state.latest_progress() {
                    if let Some((diffs, batch_progress)) =
                        live_state.flush_pending_diffs(final_progress.clone())
                    {
                        if let Some(app_handle) = app.as_ref() {
                            let event = DryRunDiffBatchEvent {
                                task_id: task_id.clone(),
                                phase: batch_progress.phase,
                                message: batch_progress.message.clone(),
                                summary: batch_progress.summary.clone(),
                                diffs,
                                target_preflight: Some(target_preflight.clone()),
                            };
                            emit_dry_run_diff_batch(
                                app_handle,
                                diff_batch_channel.as_ref(),
                                &event,
                            );
                        }

                        if let Some(job_id) = mcp_job_id.as_deref() {
                            state.mcp_jobs.try_update_progress(
                                job_id,
                                mcp_progress_from_dry_run(&batch_progress),
                                unix_now_ms(),
                            );
                        }
                    }

                    if let Some(app_handle) = app.as_ref() {
                        let event = dry_run_progress_event(&task_id, &final_progress);
                        emit_dry_run_progress(app_handle, &event);
                    }

                    if let Some(job_id) = mcp_job_id.as_deref() {
                        state.mcp_jobs.try_update_progress(
                            job_id,
                            mcp_progress_from_dry_run(&final_progress),
                            unix_now_ms(),
                        );
                    }
                }

                return Err(err);
            }
        };

        if let Some(final_progress) = live_state.latest_progress().or_else(|| {
            Some(DryRunProgress {
                phase: DryRunPhase::Comparing,
                message: "Dry run completed".to_string(),
                current: result.total_files as u64,
                total: result.total_files as u64,
                processed_bytes: result.bytes_to_copy,
                total_bytes: result.bytes_to_copy,
                summary: DryRunSummary {
                    total_files: result.total_files,
                    files_to_copy: result.files_to_copy,
                    files_modified: result.files_modified,
                    bytes_to_copy: result.bytes_to_copy,
                },
            })
        }) {
            if let Some((diffs, batch_progress)) = live_state.flush_pending_diffs(final_progress.clone()) {
                if let Some(app_handle) = app.as_ref() {
                    let event = DryRunDiffBatchEvent {
                        task_id: task_id.clone(),
                        phase: batch_progress.phase,
                        message: batch_progress.message.clone(),
                        summary: batch_progress.summary.clone(),
                        diffs,
                        target_preflight: Some(target_preflight.clone()),
                    };
                    emit_dry_run_diff_batch(app_handle, diff_batch_channel.as_ref(), &event);
                }

                if let Some(job_id) = mcp_job_id.as_deref() {
                    state.mcp_jobs.try_update_progress(
                        job_id,
                        mcp_progress_from_dry_run(&batch_progress),
                        unix_now_ms(),
                    );
                }
            }

            if let Some(app_handle) = app.as_ref() {
                let event = dry_run_progress_event(&task_id, &final_progress);
                emit_dry_run_progress(app_handle, &event);
            }

            if let Some(job_id) = mcp_job_id.as_deref() {
                state
                    .mcp_jobs
                    .try_update_progress(job_id, mcp_progress_from_dry_run(&final_progress), unix_now_ms());
            }
        }

        let result = {
            let mut result = result;
            result.target_preflight = Some(target_preflight.clone());
            result
        };

        let mut artifact = build_dry_run_artifact(
DryRunArtifactContext {
raw_source: &requested_source,
raw_target: &requested_target,
source: &source,
extra_sources: &extra_sources,
target: &target,
checksum_mode,
exclude_patterns: &options.exclude_patterns,
save_rule: options.save_rule.as_ref(),
},
&result,
&target_newer_conflicts,
)
        .await?;
        artifact.copy_history_fingerprint = options
            .copy_history
            .as_deref()
            .map(CopyHistoryLedger::fingerprint);
        store_dry_run_artifact(&task_id, artifact, state).await;

        Ok(result)
    }
    .await;

    {
        let mut running = state.dry_running_tasks.write().await;
        running.remove(&task_id);
    }

    release_task_operation(&task_id, state).await;

    match result {
        Ok(result) => {
            let unit_system = state.runtime_config.read().await.settings.data_unit_system;
            let mut msg = format!(
                "Dry run completed.\nTo copy: {} files\nTotal size: {}",
                format_number(result.files_to_copy as u64),
                format_bytes_with_unit(result.bytes_to_copy, unit_system)
            );
            if result.skipped_previously_copied > 0 {
                msg.push_str(&format!(
                    "\nSkipped (already copied): {} files",
                    format_number(result.skipped_previously_copied as u64)
                ));
            }
            state
                .log_manager
                .log("success", &msg, Some(task_id.clone()));
            if let Some(app_handle) = app.as_ref() {
                emit_runtime_dry_run_state(
                    app_handle,
                    &task_id,
                    false,
                    Some("Dry run completed".to_string()),
                );
            }
            Ok(result)
        }
        Err(e) => {
            let err_text = format!("{:#}", e);
            if err_text.contains("cancelled by user") {
                state.log_manager.log(
                    "warning",
                    "Dry run cancelled by user",
                    Some(task_id.clone()),
                );
                if let Some(app_handle) = app.as_ref() {
                    emit_runtime_dry_run_state(
                        app_handle,
                        &task_id,
                        false,
                        Some("Dry run cancelled by user".to_string()),
                    );
                }
                Err("Dry run cancelled by user".to_string())
            } else {
                let msg = format!("Dry run failed: {err_text}");
                state.log_manager.log("error", &msg, Some(task_id.clone()));
                if let Some(app_handle) = app.as_ref() {
                    emit_runtime_dry_run_state(app_handle, &task_id, false, Some(msg.clone()));
                }
                Err(err_text)
            }
        }
    }
}

async fn find_orphan_files_internal(
    task_id: String,
    source: PathBuf,
    target: PathBuf,
    exclude_patterns: Vec<String>,
    save_rule: Option<SaveRuleTemplateRecord>,
    state: &AppState,
    external_cancel_token: Option<CancellationToken>,
) -> Result<Vec<OrphanFile>, String> {
    try_acquire_task_operation(&task_id, TaskOperationKind::OrphanScan, state).await?;

    let result: Result<Vec<OrphanFile>, String> = async {
        let task_records = state
            .config_store
            .load_tasks()
            .map_err(config_store_error_to_string)?;
        let runtime_tasks: Vec<RuntimeSyncTask> =
            task_records.iter().map(to_runtime_task_record).collect();
        if let Some(issue) = find_runtime_orphan_target_conflict_issue(&task_id, &runtime_tasks)? {
            let selected_name = issue
                .task_name
                .as_deref()
                .unwrap_or(issue.task_id.as_deref().unwrap_or("unknown"));
            let conflicting_name = issue
                .conflicting_task_names
                .first()
                .map(String::as_str)
                .or_else(|| issue.conflicting_task_ids.first().map(String::as_str))
                .unwrap_or("unknown");
            return Err(match issue.code {
                RuntimeTaskValidationCode::DuplicateTarget => format!(
                    "Orphan scan blocked: '{selected_name}' shares its target with '{conflicting_name}'."
                ),
                RuntimeTaskValidationCode::TargetSubdirConflict => format!(
                    "Orphan scan blocked: '{selected_name}' uses a target nested with '{conflicting_name}'."
                ),
                _ => "Orphan scan blocked by task validation.".to_string(),
            });
        }

        let has_extra_sources = load_sync_task_by_id(&task_id, state)
            .await
            .is_ok_and(|task| !task.extra_sources.is_empty());
        let (source, target, extra_sources) = if has_extra_sources {
            // 빠진 소스가 있으면 그 파일이 전부 고아로 보이므로 모든 소스가 있어야 한다 (ADR-0039).
            let (run_sources, target) =
                resolve_task_run_paths(&task_id, &source, &target, true, state).await?;
            (run_sources.primary, target, run_sources.extras)
        } else {
            let source = resolve_path_with_uuid(source.to_str().unwrap_or(""))
                .map_err(|e| e.to_string())?;
            let target = resolve_path_with_uuid(target.to_str().unwrap_or(""))
                .map_err(|e| e.to_string())?;
            (source, target, Vec::new())
        };
        ensure_non_overlapping_paths(&source, &target)?;

        input_validation::validate_task_id(&task_id).map_err(|e| e.to_string())?;
        input_validation::validate_path_argument(source.to_str().unwrap_or(""))
            .map_err(|e| e.to_string())?;
        input_validation::validate_path_argument(target.to_str().unwrap_or(""))
            .map_err(|e| e.to_string())?;
        input_validation::validate_exclude_patterns(&exclude_patterns)
            .map_err(|e| e.to_string())?;

        let engine = SyncEngine::new(source, target).with_extra_sources(extra_sources);
        engine
            .find_orphan_files_with_cancel(
                &exclude_patterns,
                external_cancel_token,
                save_rule.as_ref(),
            )
            .await
            .map_err(|e| format!("{:#}", e))
    }
    .await;

    release_task_operation(&task_id, state).await;

    let orphans = result?;
    state.log_manager.log_with_category(
        "info",
        &format!("Orphan scan completed: {} candidates", orphans.len()),
        Some(task_id),
        LogCategory::Other,
    );

    Ok(orphans)
}

#[tauri::command]
async fn ensure_directory_exists(
    path: String,
    state: tauri::State<'_, AppState>,
) -> Result<(), String> {
    let path = validate_legacy_config_store_dir_path(Path::new(&path), &state.config_store)?;
    tokio::fs::create_dir_all(&path)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn file_exists(path: String, state: tauri::State<'_, AppState>) -> Result<bool, String> {
    let path_obj = Path::new(&path);
    if let Ok(path) = validate_legacy_config_store_dir_path(path_obj, &state.config_store) {
        return Ok(path.exists());
    }
    let (_, path) = validate_legacy_config_store_file_path(path_obj, &state.config_store)?;
    Ok(path.exists())
}

#[tauri::command]
async fn open_in_editor(path: String, state: tauri::State<'_, AppState>) -> Result<(), String> {
    use std::path::Path;

    // Path validation for security
    let path_obj = Path::new(&path);

    // Only allow absolute paths
    if !path_obj.is_absolute() {
        return Err("Only absolute paths are allowed".to_string());
    }

    // Canonicalize the path to resolve symlinks and .. components
    let canonical = path_obj
        .canonicalize()
        .map_err(|e| format!("Invalid path: {e}"))?;

    let (_, allowed_path) =
        validate_legacy_config_store_file_path(Path::new(&path), &state.config_store)?;
    let allowed_canonical = allowed_path
        .canonicalize()
        .map_err(|e| format!("Invalid config store path: {e}"))?;
    if canonical != allowed_canonical {
        return Err(format!(
            "Access denied: path is not a managed config store file: {}",
            canonical.display()
        ));
    }

    // Try to open with default system editor
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg("-t")
            .arg(&canonical)
            .spawn()
            .map_err(|e| format!("Failed to open file: {e}"))?;
    }

    #[cfg(target_os = "linux")]
    {
        // Try xdg-open first, fall back to common editors
        let editors = vec!["xdg-open", "gedit", "kate", "code", "vim"];
        let mut opened = false;

        for editor in editors {
            if std::process::Command::new(editor)
                .arg(&canonical)
                .spawn()
                .is_ok()
            {
                opened = true;
                break;
            }
        }

        if !opened {
            return Err("No suitable editor found".to_string());
        }
    }

    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("notepad.exe")
            .arg(&canonical)
            .spawn()
            .map_err(|e| format!("Failed to open file: {e}"))?;
    }

    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "Tauri command arguments preserve the existing flat IPC payload contract"
)]
#[tauri::command]
async fn sync_dry_run(
    app: AppHandle,
    webview: Webview,
    task_id: String,
    source: PathBuf,
    target: PathBuf,
    checksum_mode: bool,
    exclude_patterns: Vec<String>,
    save_rule_id: Option<String>,
    diff_batch_channel: Option<JavaScriptChannelId>,
    state: tauri::State<'_, AppState>,
) -> Result<DryRunResult, String> {
    activate_task_path_access(&task_id, state.inner()).await?;
    let save_rule = resolve_save_rule_by_id(save_rule_id.as_deref(), state.inner())?;
    sync_dry_run_internal(DryRunRequest {
        app: Some(app),
        diff_batch_channel: diff_batch_channel.map(|channel_id| channel_id.channel_on(webview)),
        task_id,
        source,
        target,
        checksum_mode,
        exclude_patterns,
        save_rule,
        state: state.inner(),
        external_cancel_token: None,
        mcp_job_id: None,
    })
    .await
}

#[tauri::command]
async fn find_orphan_files(
    task_id: String,
    source: PathBuf,
    target: PathBuf,
    exclude_patterns: Vec<String>,
    save_rule_id: Option<String>,
    state: tauri::State<'_, AppState>,
) -> Result<Vec<OrphanFile>, String> {
    activate_task_path_access(&task_id, state.inner()).await?;
    let save_rule = resolve_save_rule_by_id(save_rule_id.as_deref(), state.inner())?;
    find_orphan_files_internal(
        task_id,
        source,
        target,
        exclude_patterns,
        save_rule,
        state.inner(),
        None,
    )
    .await
}

#[tauri::command]
async fn delete_orphan_files(
    task_id: String,
    target: PathBuf,
    paths: Vec<String>,
    state: tauri::State<'_, AppState>,
) -> Result<DeleteOrphanResult, String> {
    activate_task_path_access(&task_id, state.inner()).await?;
    let target =
        resolve_path_with_uuid(target.to_str().unwrap_or("")).map_err(|e| e.to_string())?;
    input_validation::validate_task_id(&task_id).map_err(|e| e.to_string())?;
    input_validation::validate_path_argument(target.to_str().unwrap_or(""))
        .map_err(|e| e.to_string())?;
    if let Ok(task) = load_sync_task_by_id(&task_id, state.inner()).await {
        if !task.extra_sources.is_empty() {
            // 고아 목록을 만든 뒤 소스가 빠졌을 수 있으므로 삭제 직전에도 모든 소스를 확인한다.
            resolve_task_run_sources(&task, &task.source, &target, true)?;
        }
    }

    let mut relative_paths: Vec<PathBuf> = Vec::new();
    let mut invalid_count = 0usize;
    for raw_path in paths {
        let candidate = PathBuf::from(&raw_path);
        if candidate.is_absolute()
            || candidate
                .components()
                .any(|component| matches!(component, Component::ParentDir))
        {
            invalid_count += 1;
            continue;
        }
        relative_paths.push(candidate);
    }

    // `delete_orphan_paths` only operates on `target`; source is intentionally unused here.
    let engine = SyncEngine::new(PathBuf::from("."), target);
    let mut result = engine
        .delete_orphan_paths(&relative_paths)
        .await
        .map_err(|e| format!("{:#}", e))?;
    result.skipped_count += invalid_count;

    state.log_manager.log_with_category(
        "info",
        &format!(
            "Orphan delete completed: files={}, dirs={}, total_deleted={}, skipped={}, failures={}",
            result.deleted_files_count,
            result.deleted_dirs_count,
            result.deleted_count,
            result.skipped_count,
            result.failures.len()
        ),
        Some(task_id.clone()),
        LogCategory::FileDeleted,
    );

    if !result.failures.is_empty() {
        state.log_manager.log_with_category(
            "warning",
            &format!("Orphan delete failures: {}", result.failures.len()),
            Some(task_id),
            LogCategory::Other,
        );
    } else {
        state.log_manager.log_with_category(
            "success",
            "Orphan delete completed without failures",
            Some(task_id),
            LogCategory::Other,
        );
    }

    Ok(result)
}

#[tauri::command]
async fn list_conflict_review_sessions(
    state: tauri::State<'_, AppState>,
) -> Result<Vec<ConflictSessionSummary>, String> {
    Ok(list_conflict_session_summaries_internal(state.inner()).await)
}

#[tauri::command]
async fn get_conflict_review_session(
    session_id: String,
    state: tauri::State<'_, AppState>,
) -> Result<ConflictSessionDetail, String> {
    let sessions = state.conflict_review_sessions.read().await;
    let session = sessions
        .get(&session_id)
        .ok_or_else(|| format!("Conflict session not found: {session_id}"))?;
    Ok(to_conflict_detail(session))
}

#[tauri::command]
async fn open_conflict_review_window(
    session_id: String,
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
) -> Result<(), String> {
    open_conflict_review_window_internal(&session_id, &app, state.inner()).await
}

async fn open_conflict_review_window_internal<R: tauri::Runtime>(
    session_id: &str,
    app: &tauri::AppHandle<R>,
    state: &AppState,
) -> Result<(), String> {
    {
        let sessions = state.conflict_review_sessions.read().await;
        if !sessions.contains_key(session_id) {
            return Err(format!("Conflict session not found: {session_id}"));
        }
    }

    if let Some(window) = app.get_webview_window("conflict-review") {
        let _ = window.emit(
            "conflict-review-open-session",
            ConflictReviewOpenSessionEvent {
                session_id: session_id.to_string(),
            },
        );
        return bring_dialog_to_front(app, &window);
    }

    let url =
        WebviewUrl::App(format!("index.html?view=conflict-review&sessionId={session_id}").into());
    let window = WebviewWindowBuilder::new(app, "conflict-review", url)
        .title("SyncWatcher - Conflict Review")
        .inner_size(1320.0, 900.0)
        .resizable(true)
        .visible(false)
        .focused(false)
        .build()
        .map_err(|e| format!("Failed to open conflict review window: {e}"))?;
    bring_dialog_to_front(app, &window)
}

#[tauri::command]
async fn resolve_conflict_items(
    session_id: String,
    resolutions: Vec<ConflictResolutionRequest>,
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
) -> Result<ConflictResolutionResult, String> {
    resolve_conflict_items_internal(session_id, resolutions, Some(&app), state.inner()).await
}

async fn resolve_conflict_items_internal(
    session_id: String,
    resolutions: Vec<ConflictResolutionRequest>,
    app: Option<&tauri::AppHandle>,
    state: &AppState,
) -> Result<ConflictResolutionResult, String> {
    if resolutions.is_empty() {
        let pending_count = {
            let sessions = state.conflict_review_sessions.read().await;
            let session = sessions
                .get(&session_id)
                .ok_or_else(|| format!("Conflict session not found: {session_id}"))?;
            pending_conflict_count(&session.items)
        };
        return Ok(ConflictResolutionResult {
            session_id,
            requested_count: 0,
            processed_count: 0,
            pending_count,
            failures: Vec::new(),
        });
    }

    {
        let sessions = state.conflict_review_sessions.read().await;
        if !sessions.contains_key(&session_id) {
            return Err(format!("Conflict session not found: {session_id}"));
        }
    }

    let mut processed_count = 0usize;
    let mut failures = Vec::new();

    for request in &resolutions {
        let item_snapshot = {
            let sessions = state.conflict_review_sessions.read().await;
            let Some(session) = sessions.get(&session_id) else {
                break;
            };
            session
                .items
                .iter()
                .find(|item| item.id == request.item_id)
                .cloned()
                .map(|item| (item, session.task_id.clone(), session.target_root.clone()))
        };

        let Some((item_snapshot, session_task_id, session_target_root)) = item_snapshot else {
            failures.push(ConflictResolutionFailure {
                item_id: request.item_id.clone(),
                message: "Conflict item not found".to_string(),
            });
            continue;
        };

        if item_snapshot.status != ConflictItemStatus::Pending {
            continue;
        }

        let source_path = PathBuf::from(&item_snapshot.source_path);
        let target_path = PathBuf::from(&item_snapshot.target_path);
        let target_root = PathBuf::from(session_target_root);

        match (
            read_current_conflict_file_info(&source_path).await,
            read_current_conflict_file_info(&target_path).await,
        ) {
            (Ok(current_source), Ok(current_target)) => {
                let source_changed =
                    conflict_file_info_changed(&item_snapshot.source, &current_source);
                let target_changed =
                    conflict_file_info_changed(&item_snapshot.target, &current_target);
                if source_changed || target_changed {
                    state.log_manager.log_with_category(
                        "warning",
                        &format!(
                            "Conflict item changed since detection: {} (source_changed={}, target_changed={})",
                            item_snapshot.relative_path, source_changed, target_changed
                        ),
                        Some(session_task_id.clone()),
                        LogCategory::Other,
                    );
                }
            }
            (Err(source_err), Err(target_err)) => {
                state.log_manager.log_with_category(
                    "warning",
                    &format!(
                        "Conflict preflight metadata check failed for source and target ({}): source_error='{}', target_error='{}'",
                        item_snapshot.relative_path, source_err, target_err
                    ),
                    Some(session_task_id.clone()),
                    LogCategory::Other,
                );
            }
            (Err(source_err), _) => {
                state.log_manager.log_with_category(
                    "warning",
                    &format!(
                        "Conflict preflight metadata check failed for source ({}): {}",
                        item_snapshot.relative_path, source_err
                    ),
                    Some(session_task_id.clone()),
                    LogCategory::Other,
                );
            }
            (_, Err(target_err)) => {
                state.log_manager.log_with_category(
                    "warning",
                    &format!(
                        "Conflict preflight metadata check failed for target ({}): {}",
                        item_snapshot.relative_path, target_err
                    ),
                    Some(session_task_id.clone()),
                    LogCategory::Other,
                );
            }
        }

        let apply_result: Result<(ConflictItemStatus, Option<String>), String> = match request
            .action
        {
            ConflictResolutionAction::Skip => Ok((
                ConflictItemStatus::Skipped,
                Some("User chose to skip this conflict item.".to_string()),
            )),
            ConflictResolutionAction::ForceCopy => {
                let producer_id = runtime_conflict_producer_id(
                    &session_id,
                    &request.item_id,
                    RuntimeProducerKind::ConflictForceCopy,
                );
                let target_key = resolved_path_key(target_path.to_string_lossy().as_ref())?;
                register_runtime_producer(
                    producer_id.clone(),
                    RuntimeProducerKind::ConflictForceCopy,
                    target_key.clone(),
                    state,
                )
                .await;

                let apply_result =
                    copy_file_preserve_under_root(&source_path, &target_root, &target_path)
                        .await
                        .map(|_| {
                            (
                                ConflictItemStatus::ForceCopied,
                                Some("Copied source file to target (force overwrite).".to_string()),
                            )
                        });

                finish_runtime_producer(
                    &producer_id,
                    &target_key,
                    apply_result.is_ok(),
                    app,
                    state,
                )
                .await;

                apply_result
            }
            ConflictResolutionAction::RenameThenCopy => {
                let producer_id = runtime_conflict_producer_id(
                    &session_id,
                    &request.item_id,
                    RuntimeProducerKind::ConflictRenameThenCopy,
                );
                let target_key = resolved_path_key(target_path.to_string_lossy().as_ref())?;
                register_runtime_producer(
                    producer_id.clone(),
                    RuntimeProducerKind::ConflictRenameThenCopy,
                    target_key.clone(),
                    state,
                )
                .await;

                let apply_result = async {
                    let source_path = source_path.clone();
                    let target_path = target_path.clone();
                    let target_root = target_root.clone();
                    let parent = match target_path.parent() {
                        Some(value) => value.to_path_buf(),
                        None => Err("Target file parent directory is invalid".to_string())?,
                    };
                    reject_symlink_destination_under_root(&target_root, &target_path).await?;
                    tokio::fs::create_dir_all(&parent)
                        .await
                        .map_err(|e| format!("Failed to ensure target parent directory: {e}"))?;
                    reject_symlink_destination_under_root(&target_root, &target_path).await?;

                    if tokio::fs::symlink_metadata(&target_path).await.is_err() {
                        Err("Target file does not exist for safe copy rename".to_string())?;
                    }

                    let file_name = source_path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or("file");
                    let (stem, ext) = match file_name.rsplit_once('.') {
                        Some((left, right)) if !left.is_empty() && !right.is_empty() => {
                            (left.to_string(), Some(right.to_string()))
                        }
                        _ => (file_name.to_string(), None),
                    };
                    let timestamp =
                        safe_copy_timestamp_label(item_snapshot.source.modified_unix_ms);

                    let mut renamed_to: Option<PathBuf> = None;
                    for attempt in 0..20u64 {
                        let seq = state.conflict_review_seq.fetch_add(1, Ordering::SeqCst) + 1;
                        let seed = (unix_now_ms() as u64)
                            .wrapping_add(seq)
                            .wrapping_add(attempt);
                        let suffix = random_suffix_token(seed);
                        let backup_name = if let Some(ext) = ext.as_deref() {
                            format!("{stem}_{timestamp}_{suffix}.{ext}")
                        } else {
                            format!("{stem}_{timestamp}_{suffix}")
                        };
                        let backup_path = parent.as_path().join(backup_name);
                        reject_symlink_destination_under_root(&target_root, &backup_path).await?;
                        if tokio::fs::symlink_metadata(&backup_path).await.is_ok() {
                            continue;
                        }

                        tokio::fs::rename(&target_path, &backup_path)
                            .await
                            .map_err(|e| format!("Failed to rename target file: {e}"))?;
                        renamed_to = Some(backup_path);
                        break;
                    }

                    let renamed_to = match renamed_to {
                        Some(value) => value,
                        None => {
                            Err("Failed to generate non-conflicting backup file name".to_string())?
                        }
                    };

                    copy_file_preserve_under_root(&source_path, &target_root, &target_path)
                        .await
                        .map(|_| {
                            (
                                ConflictItemStatus::SafeCopied,
                                Some(format!(
                                    "Renamed existing target to '{}' and copied source file.",
                                    renamed_to.to_string_lossy()
                                )),
                            )
                        })
                        .map_err(|e| {
                            format!(
                                "Target was renamed to '{}' but source copy failed: {}",
                                renamed_to.to_string_lossy(),
                                e
                            )
                        })
                }
                .await;

                finish_runtime_producer(
                    &producer_id,
                    &target_key,
                    apply_result.is_ok(),
                    app,
                    state,
                )
                .await;

                apply_result
            }
        };

        match apply_result {
            Ok((next_status, note)) => {
                processed_count += 1;
                let note_for_log = note.clone();
                let mut sessions = state.conflict_review_sessions.write().await;
                if let Some(session) = sessions.get_mut(&session_id) {
                    if let Some(item) = session
                        .items
                        .iter_mut()
                        .find(|item| item.id == request.item_id)
                    {
                        item.status = next_status;
                        item.note = note;
                        item.resolved_at_unix_ms = Some(unix_now_ms());
                    }
                }
                drop(sessions);
                log_conflict_resolution_success(
                    state,
                    app,
                    &session_task_id,
                    &session_id,
                    &item_snapshot,
                    &request.action,
                    note_for_log.as_deref(),
                );
            }
            Err(error) => {
                failures.push(ConflictResolutionFailure {
                    item_id: request.item_id.clone(),
                    message: error.clone(),
                });
                let mut sessions = state.conflict_review_sessions.write().await;
                if let Some(session) = sessions.get_mut(&session_id) {
                    if let Some(item) = session
                        .items
                        .iter_mut()
                        .find(|item| item.id == request.item_id)
                    {
                        item.note = Some(error);
                    }
                }
                drop(sessions);
                log_conflict_resolution_failure(
                    state,
                    app,
                    &session_task_id,
                    &session_id,
                    &item_snapshot,
                    &request.action,
                    failures
                        .last()
                        .map(|failure| failure.message.as_str())
                        .unwrap_or("Conflict resolution failed"),
                );
            }
        }
    }

    let pending_count = {
        let sessions = state.conflict_review_sessions.read().await;
        let session = sessions
            .get(&session_id)
            .ok_or_else(|| format!("Conflict session not found: {session_id}"))?;
        pending_conflict_count(&session.items)
    };

    if let Some(app) = app {
        emit_conflict_review_queue_changed(app, state).await;
        let _ = app.emit(
            "conflict-review-session-updated",
            ConflictReviewSessionUpdatedEvent {
                session_id: session_id.clone(),
                pending_count,
            },
        );
    }

    Ok(ConflictResolutionResult {
        session_id,
        requested_count: resolutions.len(),
        processed_count,
        pending_count,
        failures,
    })
}

#[tauri::command]
async fn close_conflict_review_session(
    session_id: String,
    force_skip_pending: bool,
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
) -> Result<CloseConflictReviewSessionResult, String> {
    close_conflict_review_session_internal(
        session_id,
        force_skip_pending,
        Some(&app),
        state.inner(),
    )
    .await
}

async fn close_conflict_review_session_internal(
    session_id: String,
    force_skip_pending: bool,
    app: Option<&tauri::AppHandle>,
    state: &AppState,
) -> Result<CloseConflictReviewSessionResult, String> {
    let mut sessions = state.conflict_review_sessions.write().await;
    let Some(session) = sessions.get_mut(&session_id) else {
        return Err(format!("Conflict session not found: {session_id}"));
    };

    let had_pending = pending_conflict_count(&session.items) > 0;
    if had_pending && !force_skip_pending {
        return Ok(CloseConflictReviewSessionResult {
            closed: false,
            had_pending: true,
            skipped_count: 0,
        });
    }

    let session_task_id = session.task_id.clone();
    let mut skipped_count = 0usize;
    if had_pending && force_skip_pending {
        for item in &mut session.items {
            if item.status == ConflictItemStatus::Pending {
                item.status = ConflictItemStatus::Skipped;
                item.note = Some("Skipped when session closed with pending items.".to_string());
                item.resolved_at_unix_ms = Some(unix_now_ms());
                skipped_count += 1;
                log_conflict_skip_on_close(state, app, &session_task_id, &session_id, item);
            }
        }
    }

    sessions.remove(&session_id);
    drop(sessions);

    if let Some(app) = app {
        emit_conflict_review_queue_changed(app, state).await;
        let _ = app.emit(
            "conflict-review-session-updated",
            ConflictReviewSessionUpdatedEvent {
                session_id,
                pending_count: 0,
            },
        );
    }

    Ok(CloseConflictReviewSessionResult {
        closed: true,
        had_pending,
        skipped_count,
    })
}

#[tauri::command]
async fn get_conflict_item_preview(
    session_id: String,
    item_id: String,
    max_bytes: Option<usize>,
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
) -> Result<ConflictPreviewPayload, String> {
    let (source_path, target_path) = {
        let sessions = state.conflict_review_sessions.read().await;
        let session = sessions
            .get(&session_id)
            .ok_or_else(|| format!("Conflict session not found: {session_id}"))?;
        let item = session
            .items
            .iter()
            .find(|entry| entry.id == item_id)
            .ok_or_else(|| format!("Conflict item not found: {item_id}"))?;
        (item.source_path.clone(), item.target_path.clone())
    };

    let max_bytes = max_bytes.unwrap_or(64 * 1024).clamp(1024, 512 * 1024);
    let mut kind = preview_kind_for_path(&source_path).to_string();

    let mut source_text = None;
    let mut target_text = None;
    let mut source_truncated = false;
    let mut target_truncated = false;

    if kind == "text" {
        let (left, left_truncated) = read_text_preview(&source_path, max_bytes).await;
        let (right, right_truncated) = read_text_preview(&target_path, max_bytes).await;
        source_text = left;
        target_text = right;
        source_truncated = left_truncated;
        target_truncated = right_truncated;
        if source_text.is_none() || target_text.is_none() {
            kind = "other".to_string();
        }
    } else if matches!(kind.as_str(), "image" | "video") {
        allow_asset_preview_file(&app, &source_path)?;
        allow_asset_preview_file(&app, &target_path)?;
    }

    Ok(ConflictPreviewPayload {
        kind,
        source_text,
        target_text,
        source_truncated,
        target_truncated,
    })
}

#[tauri::command]
fn list_volumes() -> Result<Vec<system_integration::VolumeInfo>, String> {
    let monitor = DiskMonitor::new();
    monitor.list_volumes().map_err(|e| e.to_string())
}

#[tauri::command]
fn get_removable_volumes() -> Result<Vec<system_integration::VolumeInfo>, String> {
    let monitor = DiskMonitor::new();
    monitor.get_removable_volumes().map_err(|e| e.to_string())
}

/// Disk UUID로 현재 마운트된 볼륨의 경로를 찾습니다.
/// SD 카드 포맷 후 이름이 변경되어도 동일한 디바이스를 찾을 수 있습니다.
#[tauri::command]
fn resolve_path_by_uuid(disk_uuid: String) -> Result<std::path::PathBuf, String> {
    let monitor = DiskMonitor::new();
    let volumes = monitor.list_volumes().map_err(|e| e.to_string())?;

    for volume in volumes {
        if let Some(ref uuid) = volume.disk_uuid {
            if uuid == &disk_uuid {
                return Ok(volume.mount_point);
            }
        }
    }

    Err(format!("볼륨을 찾을 수 없습니다. UUID: {}", disk_uuid))
}

/// Removable 디스크를 언마운트합니다.
#[tauri::command]
async fn unmount_volume(path: PathBuf, state: tauri::State<'_, AppState>) -> Result<(), String> {
    let resolved_path =
        resolve_path_with_uuid(path.to_str().unwrap_or("")).map_err(|e| e.to_string())?;
    DiskMonitor::unmount_volume(&resolved_path).map_err(|e| e.to_string())?;

    state.log_manager.log_with_category(
        "success",
        &format!("Volume unmounted: {}", resolved_path.display()),
        None,
        LogCategory::VolumeUnmounted,
    );

    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "Tauri command arguments preserve the existing flat IPC payload contract"
)]
#[tauri::command]
async fn start_sync(
    task_id: String,
    task_name: Option<String>,
    source: PathBuf,
    target: PathBuf,
    checksum_mode: bool,
    verify_after_copy: bool,
    exclude_patterns: Vec<String>,
    save_rule_id: Option<String>,
    app: tauri::AppHandle,
    webview: Webview,
    file_batch_channel: Option<JavaScriptChannelId>,
    state: tauri::State<'_, AppState>,
) -> Result<SyncExecutionResult, String> {
    activate_task_path_access(&task_id, state.inner()).await?;
    let save_rule = resolve_save_rule_by_id(save_rule_id.as_deref(), state.inner())?;
    let result = execute_sync_internal(SyncExecutionRequest {
        task_id,
        task_name: task_name.unwrap_or_else(|| "Manual Sync".to_string()),
        source,
        target,
        checksum_mode,
        verify_after_copy,
        exclude_patterns,
        save_rule,
        app,
        state: state.inner().clone(),
        sync_slot_pre_acquired: false,
        sync_origin: SyncOrigin::Manual,
        external_cancel_token: None,
        mcp_job_id: None,
        file_batch_channel: file_batch_channel.map(|channel_id| channel_id.channel_on(webview)),
        prepared_dry_run_artifact: None,
    })
    .await
    .map_err(|error| error.error_detail)?;

    Ok(result)
}

#[tauri::command]
async fn start_sync_from_dry_run(
    task_id: String,
    app: tauri::AppHandle,
    webview: Webview,
    file_batch_channel: Option<JavaScriptChannelId>,
    state: tauri::State<'_, AppState>,
) -> Result<SyncExecutionResult, String> {
    let (task, exclude_patterns, save_rule) = load_task_context(&task_id, state.inner()).await?;
    let artifact = load_dry_run_artifact(&task_id, state.inner())
        .await
        .ok_or_else(|| DRY_RUN_ARTIFACT_MISSING_ERROR.to_string())?;

    let result = execute_sync_internal(SyncExecutionRequest {
        task_id: task.id.clone(),
        task_name: task.name.clone(),
        source: PathBuf::from(task.source.clone()),
        target: PathBuf::from(task.target.clone()),
        checksum_mode: task.checksum_mode,
        verify_after_copy: task.verify_after_copy,
        exclude_patterns,
        save_rule,
        app,
        state: state.inner().clone(),
        sync_slot_pre_acquired: false,
        sync_origin: SyncOrigin::Manual,
        external_cancel_token: None,
        mcp_job_id: None,
        file_batch_channel: file_batch_channel.map(|channel_id| channel_id.channel_on(webview)),
        prepared_dry_run_artifact: Some(artifact),
    })
    .await
    .map_err(|error| error.error_detail)?;

    Ok(result)
}

#[tauri::command]
async fn subscribe_task_log_batches(
    task_id: String,
    batch_channel: JavaScriptChannelId,
    webview: Webview,
    state: tauri::State<'_, AppState>,
) -> Result<String, String> {
    input_validation::validate_task_id(&task_id).map_err(|e| e.to_string())?;
    let subscription_seq = state
        .task_log_batch_subscription_seq
        .fetch_add(1, Ordering::SeqCst)
        + 1;
    let subscription_id = format!("task-log-batch-{subscription_seq}");
    let mut subscriptions = state.task_log_batch_subscriptions.lock().unwrap();
    subscriptions.insert(
        subscription_id.clone(),
        TaskLogBatchSubscription {
            task_id,
            batch_channel: batch_channel.channel_on(webview),
        },
    );
    Ok(subscription_id)
}

#[tauri::command]
async fn unsubscribe_task_log_batches(
    subscription_id: String,
    state: tauri::State<'_, AppState>,
) -> Result<bool, String> {
    let mut subscriptions = state.task_log_batch_subscriptions.lock().unwrap();
    Ok(subscriptions.remove(&subscription_id).is_some())
}

#[tauri::command]
async fn list_sync_tasks(state: tauri::State<'_, AppState>) -> Result<SyncTasksEnvelope, String> {
    let tasks = state
        .config_store
        .load_tasks()
        .map_err(config_store_error_to_string)?;
    Ok(SyncTasksEnvelope { tasks })
}

#[tauri::command]
async fn find_sync_task_source_recommendations(
    state: tauri::State<'_, AppState>,
) -> Result<SyncTaskSourceRecommendationsEnvelope, String> {
    let recommendations = find_sync_task_source_recommendations_internal(state.inner()).await?;
    Ok(SyncTaskSourceRecommendationsEnvelope { recommendations })
}

#[tauri::command]
async fn get_sync_task(
    task_id: String,
    state: tauri::State<'_, AppState>,
) -> Result<SyncTaskEnvelope, String> {
    input_validation::validate_task_id(&task_id).map_err(|e| e.to_string())?;
    let tasks = state
        .config_store
        .load_tasks()
        .map_err(config_store_error_to_string)?;
    let task = tasks
        .into_iter()
        .find(|task| task.id == task_id)
        .ok_or_else(|| format!("Sync task not found: {task_id}"))?;
    Ok(SyncTaskEnvelope { task })
}

#[tauri::command]
async fn create_sync_task(
    task: SyncTaskRecord,
    source_credential: Option<NetworkCredentialPayload>,
    target_credential: Option<NetworkCredentialPayload>,
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
) -> Result<SyncTaskEnvelope, String> {
    let task = create_sync_task_internal(
        task,
        source_credential,
        target_credential,
        Some(&app),
        state.inner(),
    )
    .await?;
    Ok(SyncTaskEnvelope { task })
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct SyncTaskUpdatePayload {
    name: Option<String>,
    source: Option<String>,
    source_bookmark: Option<String>,
    source_network_mount: Option<NetworkMountRecord>,
    source_credential: Option<NetworkCredentialPayload>,
    target: Option<String>,
    target_bookmark: Option<String>,
    target_network_mount: Option<NetworkMountRecord>,
    target_credential: Option<NetworkCredentialPayload>,
    checksum_mode: Option<bool>,
    verify_after_copy: Option<bool>,
    exclusion_sets: Option<Vec<String>>,
    watch_mode: Option<bool>,
    auto_unmount: Option<bool>,
    source_type: Option<config_store::SourceType>,
    source_uuid: Option<String>,
    source_uuid_type: Option<config_store::SourceUuidType>,
    source_sub_path: Option<String>,
    source_identity: Option<config_store::SourceIdentitySnapshot>,
    recurring_schedules: Option<Vec<RecurringScheduleRecord>>,
    /// `null`이면 해제, 생략하면 유지.
    #[serde(default, deserialize_with = "config_store::deserialize_double_option")]
    save_rule_id: Option<Option<String>>,
    /// 있으면 추가 소스 목록 전체를 바꾼다.
    #[serde(default)]
    extra_sources: Option<Vec<config_store::ExtraSourceRecord>>,
    #[serde(default)]
    skip_previously_copied: Option<bool>,
}

#[tauri::command]
async fn update_sync_task(
    id: String,
    updates: SyncTaskUpdatePayload,
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
) -> Result<SyncTaskEnvelope, String> {
    let task = patch_sync_task_internal(
        config_store::UpdateSyncTaskRequest {
            task_id: id,
            name: updates.name,
            source: updates.source,
            source_bookmark: updates.source_bookmark,
            source_network_mount: updates.source_network_mount,
            target: updates.target,
            target_bookmark: updates.target_bookmark,
            target_network_mount: updates.target_network_mount,
            checksum_mode: updates.checksum_mode,
            verify_after_copy: updates.verify_after_copy,
            exclusion_sets: updates.exclusion_sets,
            watch_mode: updates.watch_mode,
            auto_unmount: updates.auto_unmount,
            source_type: updates.source_type,
            source_uuid: updates.source_uuid,
            source_uuid_type: updates.source_uuid_type,
            source_sub_path: updates.source_sub_path,
            source_identity: updates.source_identity,
            recurring_schedules: updates.recurring_schedules,
            save_rule_id: updates.save_rule_id,
            extra_sources: updates.extra_sources,
            skip_previously_copied: updates.skip_previously_copied,
        },
        updates.source_credential,
        updates.target_credential,
        app,
        state.inner(),
    )
    .await?;
    Ok(SyncTaskEnvelope { task })
}

#[tauri::command]
async fn delete_sync_task(
    id: String,
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
) -> Result<DeleteResultEnvelope, String> {
    let deleted = delete_sync_task_internal(id, app, state.inner()).await?;
    Ok(DeleteResultEnvelope { deleted })
}

#[tauri::command]
async fn list_supported_timezones() -> Result<Vec<String>, String> {
    Ok(supported_timezone_names())
}

#[tauri::command]
async fn get_recurring_schedule_history(
    task_id: String,
    schedule_id: String,
    state: tauri::State<'_, AppState>,
) -> Result<Vec<RecurringScheduleHistoryEntry>, String> {
    input_validation::validate_task_id(&task_id).map_err(|e| e.to_string())?;
    input_validation::validate_task_id(&schedule_id).map_err(|e| e.to_string())?;
    state
        .recurring_schedule_history_store
        .read_history(&task_id, &schedule_id)
}

#[tauri::command]
async fn clear_recurring_schedule_history(
    task_id: String,
    schedule_id: String,
    state: tauri::State<'_, AppState>,
) -> Result<DeleteResultEnvelope, String> {
    input_validation::validate_task_id(&task_id).map_err(|e| e.to_string())?;
    input_validation::validate_task_id(&schedule_id).map_err(|e| e.to_string())?;
    state
        .recurring_schedule_history_store
        .clear_history(&task_id, &schedule_id)?;
    Ok(DeleteResultEnvelope { deleted: true })
}

#[derive(Debug, Clone, Copy, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
enum CancelOperationType {
    Sync,
    DryRun,
}

async fn cancel_operation_internal(
    task_id: &str,
    operation_type: CancelOperationType,
    state: &AppState,
) -> bool {
    let token = match operation_type {
        CancelOperationType::Sync => {
            let tokens = state.cancel_tokens.read().await;
            tokens.get(task_id).cloned()
        }
        CancelOperationType::DryRun => {
            let tokens = state.dry_run_cancel_tokens.read().await;
            tokens.get(task_id).cloned()
        }
    };

    if let Some(token) = token {
        token.cancel();
        let message = match operation_type {
            CancelOperationType::Sync => "Sync cancelled by user",
            CancelOperationType::DryRun => "Dry run cancelled by user",
        };
        state
            .log_manager
            .log("warning", message, Some(task_id.to_string()));
        true
    } else {
        false
    }
}

/// 실행 중인 동기화 작업을 취소합니다.
#[tauri::command]
async fn cancel_operation(
    task_id: String,
    operation_type: CancelOperationType,
    state: tauri::State<'_, AppState>,
) -> Result<bool, String> {
    Ok(cancel_operation_internal(&task_id, operation_type, state.inner()).await)
}

/// 파일 시스템 감시를 시작합니다.
#[tauri::command]
async fn start_watch(
    task_id: String,
    source_path: PathBuf,
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
) -> Result<(), String> {
    let started_task_id = task_id.clone();
    let _ = start_watch_internal(
        task_id,
        source_path,
        app.clone(),
        state.inner().clone(),
        false,
    )
    .await?;
    emit_runtime_watch_state(&app, &started_task_id, true, None);
    Ok(())
}

/// 파일 시스템 감시를 중지합니다.
#[tauri::command]
async fn stop_watch(
    task_id: String,
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
) -> Result<(), String> {
    {
        let mut sources = state.runtime_watch_sources.write().await;
        sources.remove(&task_id);
    }
    remove_runtime_sync_task_state(&task_id, state.inner()).await;

    let mut manager = state.watcher_manager.write().await;
    manager
        .stop_watching(&task_id)
        .map_err(|e| format!("{}:{}", error_codes::ERR_WATCH_STOP_FAILED, e))?;

    state.log_manager.log_with_category(
        "info",
        "Watch stopped",
        Some(task_id.clone()),
        LogCategory::WatchStopped,
    );
    emit_runtime_sync_queue_state(
        &app,
        &task_id,
        false,
        Some("Watch manually stopped".to_string()),
    );
    emit_runtime_watch_state(&app, &task_id, false, None);
    Ok(())
}

/// 현재 감시 중인 Task 목록을 반환합니다.
#[tauri::command]
async fn get_watching_tasks(state: tauri::State<'_, AppState>) -> Result<Vec<String>, String> {
    let manager = state.watcher_manager.read().await;
    Ok(manager.get_watching_tasks())
}

#[tauri::command]
async fn runtime_set_config(
    payload: RuntimeConfigPayload,
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
) -> Result<RuntimeState, String> {
    let _apply_guard = state.runtime_config_apply_lock.clone().lock_owned().await;

    validate_runtime_tasks(&payload.tasks)?;
    let valid_task_ids: HashSet<String> =
        payload.tasks.iter().map(|task| task.id.clone()).collect();

    for set in &payload.exclusion_sets {
        input_validation::validate_exclude_patterns(&set.patterns).map_err(|e| e.to_string())?;
    }
    validate_save_rule_templates(&payload.save_rule_templates)
        .map_err(config_store_error_to_string)?;

    {
        let mut config = state.runtime_config.write().await;
        *config = payload;
    }
    prune_auto_unmount_session_disabled_tasks(&valid_task_ids, state.inner()).await;

    reconcile_runtime_watchers(app.clone(), state.inner().clone()).await?;

    if state
        .runtime_initial_watch_bootstrapped
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_ok()
    {
        enqueue_initial_runtime_watch_syncs(app.clone(), state.inner().clone()).await;
    }

    Ok(runtime_get_state_internal(state.inner()).await)
}

#[tauri::command]
async fn runtime_validate_tasks(
    tasks: Vec<RuntimeSyncTask>,
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
) -> Result<RuntimeTaskValidationResult, String> {
    if let Some(issue) = find_runtime_task_validation_issue(&tasks) {
        record_runtime_validation_issue(&issue, Some(&app), state.inner());
        return Ok(RuntimeTaskValidationResult {
            ok: false,
            issue: Some(issue),
        });
    }

    Ok(RuntimeTaskValidationResult {
        ok: true,
        issue: None,
    })
}

#[tauri::command]
async fn runtime_validate_orphan_scan(
    task_id: String,
    tasks: Vec<RuntimeSyncTask>,
) -> Result<RuntimeTaskValidationResult, String> {
    let issue = find_runtime_orphan_target_conflict_issue(&task_id, &tasks)?;

    Ok(RuntimeTaskValidationResult {
        ok: issue.is_none(),
        issue,
    })
}

#[tauri::command]
async fn runtime_get_state(state: tauri::State<'_, AppState>) -> Result<RuntimeState, String> {
    Ok(runtime_get_state_internal(state.inner()).await)
}

#[tauri::command]
async fn set_auto_unmount_session_disabled(
    task_id: String,
    disabled: bool,
    state: tauri::State<'_, AppState>,
) -> Result<(), String> {
    input_validation::validate_task_id(&task_id).map_err(|e| e.to_string())?;
    set_auto_unmount_session_disabled_internal(&task_id, disabled, state.inner()).await;
    Ok(())
}

#[tauri::command]
async fn is_auto_unmount_session_disabled(
    task_id: String,
    state: tauri::State<'_, AppState>,
) -> Result<bool, String> {
    input_validation::validate_task_id(&task_id).map_err(|e| e.to_string())?;
    Ok(is_auto_unmount_session_disabled_internal(&task_id, state.inner()).await)
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct TaskIdParams {
    task_id: String,
}

async fn load_task_context(
    task_id: &str,
    state: &AppState,
) -> Result<(SyncTaskRecord, Vec<String>, Option<SaveRuleTemplateRecord>), String> {
    let tasks = state
        .config_store
        .load_tasks()
        .map_err(config_store_error_to_string)?;
    let exclusion_sets = state
        .config_store
        .load_exclusion_sets()
        .map_err(config_store_error_to_string)?;
    let task = tasks
        .into_iter()
        .find(|candidate| candidate.id == task_id)
        .ok_or_else(|| format!("Sync task not found: {task_id}"))?;
    let runtime_task = to_runtime_task_record(&task);
    let runtime_sets: Vec<RuntimeExclusionSet> = exclusion_sets
        .iter()
        .map(to_runtime_exclusion_set_record)
        .collect();
    let exclude_patterns = resolve_runtime_exclude_patterns(&runtime_task, &runtime_sets);
    let save_rule_templates = state
        .config_store
        .load_save_rule_templates()
        .map_err(config_store_error_to_string)?;
    let save_rule = resolve_runtime_save_rule(&runtime_task, &save_rule_templates);
    Ok((task, exclude_patterns, save_rule))
}

async fn spawn_mcp_sync_job(
    task_id: String,
    app: tauri::AppHandle,
    state: AppState,
) -> Result<String, String> {
    let (task, exclude_patterns, save_rule) = load_task_context(&task_id, &state).await?;
    let seq = state.mcp_job_seq.fetch_add(1, Ordering::SeqCst) + 1;
    let job_id = next_mcp_job_id(McpJobKind::Sync, seq);
    let now = unix_now_ms();
    let job = McpJobRecord::new(job_id.clone(), McpJobKind::Sync, Some(task.id.clone()), now);
    state.mcp_jobs.insert_job(job).await;

    let cancel_token = CancellationToken::new();
    state
        .mcp_jobs
        .attach_cancel_token(&job_id, cancel_token.clone())
        .await;

    let app_for_job = app.clone();
    let state_for_job = state.clone();
    let job_id_for_job = job_id.clone();
    tauri::async_runtime::spawn(async move {
        state_for_job
            .mcp_jobs
            .set_status(&job_id_for_job, McpJobStatus::Running, unix_now_ms())
            .await;
        let result = execute_sync_internal(SyncExecutionRequest {
            task_id: task.id.clone(),
            task_name: task.name.clone(),
            source: PathBuf::from(task.source.clone()),
            target: PathBuf::from(task.target.clone()),
            checksum_mode: task.checksum_mode,
            verify_after_copy: task.verify_after_copy,
            exclude_patterns,
            save_rule,
            app: app_for_job,
            state: state_for_job.clone(),
            sync_slot_pre_acquired: false,
            sync_origin: SyncOrigin::Manual,
            external_cancel_token: Some(cancel_token.clone()),
            mcp_job_id: Some(job_id_for_job.clone()),
            file_batch_channel: None,
            prepared_dry_run_artifact: None,
        })
        .await;
        state_for_job
            .mcp_jobs
            .detach_cancel_token(&job_id_for_job)
            .await;

        match result {
            Ok(result) => {
                if let Ok(json) = serde_json::to_value(result) {
                    state_for_job
                        .mcp_jobs
                        .complete_job(&job_id_for_job, json, unix_now_ms())
                        .await;
                } else {
                    state_for_job
                        .mcp_jobs
                        .fail_job(
                            &job_id_for_job,
                            "Failed to serialize sync result".to_string(),
                            unix_now_ms(),
                        )
                        .await;
                }
            }
            Err(error) => {
                if cancel_token.is_cancelled() {
                    state_for_job
                        .mcp_jobs
                        .mark_cancelled(&job_id_for_job, unix_now_ms())
                        .await;
                } else {
                    state_for_job
                        .mcp_jobs
                        .fail_job(&job_id_for_job, error.error_detail, unix_now_ms())
                        .await;
                }
            }
        }
    });

    Ok(job_id)
}

async fn spawn_mcp_dry_run_job(
    task_id: String,
    app: AppHandle,
    state: AppState,
) -> Result<String, String> {
    let (task, exclude_patterns, save_rule) = load_task_context(&task_id, &state).await?;
    let seq = state.mcp_job_seq.fetch_add(1, Ordering::SeqCst) + 1;
    let job_id = next_mcp_job_id(McpJobKind::DryRun, seq);
    state
        .mcp_jobs
        .insert_job(McpJobRecord::new(
            job_id.clone(),
            McpJobKind::DryRun,
            Some(task.id.clone()),
            unix_now_ms(),
        ))
        .await;

    let cancel_token = CancellationToken::new();
    state
        .mcp_jobs
        .attach_cancel_token(&job_id, cancel_token.clone())
        .await;

    let state_for_job = state.clone();
    let job_id_for_job = job_id.clone();
    tauri::async_runtime::spawn(async move {
        state_for_job
            .mcp_jobs
            .set_status(&job_id_for_job, McpJobStatus::Running, unix_now_ms())
            .await;
        let result = sync_dry_run_internal(DryRunRequest {
            app: Some(app.clone()),
            diff_batch_channel: None,
            task_id: task.id.clone(),
            source: PathBuf::from(task.source.clone()),
            target: PathBuf::from(task.target.clone()),
            checksum_mode: task.checksum_mode,
            exclude_patterns,
            save_rule,
            state: &state_for_job,
            external_cancel_token: Some(cancel_token.clone()),
            mcp_job_id: Some(job_id_for_job.clone()),
        })
        .await;
        state_for_job
            .mcp_jobs
            .detach_cancel_token(&job_id_for_job)
            .await;

        match result {
            Ok(result) => {
                if let Ok(json) = serde_json::to_value(result) {
                    state_for_job
                        .mcp_jobs
                        .complete_job(&job_id_for_job, json, unix_now_ms())
                        .await;
                } else {
                    state_for_job
                        .mcp_jobs
                        .fail_job(
                            &job_id_for_job,
                            "Failed to serialize dry-run result".to_string(),
                            unix_now_ms(),
                        )
                        .await;
                }
            }
            Err(error) => {
                if cancel_token.is_cancelled() {
                    state_for_job
                        .mcp_jobs
                        .mark_cancelled(&job_id_for_job, unix_now_ms())
                        .await;
                } else {
                    state_for_job
                        .mcp_jobs
                        .fail_job(&job_id_for_job, error, unix_now_ms())
                        .await;
                }
            }
        }
    });

    Ok(job_id)
}

async fn spawn_mcp_orphan_scan_job(task_id: String, state: AppState) -> Result<String, String> {
    let (task, exclude_patterns, save_rule) = load_task_context(&task_id, &state).await?;
    let seq = state.mcp_job_seq.fetch_add(1, Ordering::SeqCst) + 1;
    let job_id = next_mcp_job_id(McpJobKind::OrphanScan, seq);
    state
        .mcp_jobs
        .insert_job(McpJobRecord::new(
            job_id.clone(),
            McpJobKind::OrphanScan,
            Some(task.id.clone()),
            unix_now_ms(),
        ))
        .await;

    let cancel_token = CancellationToken::new();
    state
        .mcp_jobs
        .attach_cancel_token(&job_id, cancel_token.clone())
        .await;

    let state_for_job = state.clone();
    let job_id_for_job = job_id.clone();
    tauri::async_runtime::spawn(async move {
        state_for_job
            .mcp_jobs
            .set_status(&job_id_for_job, McpJobStatus::Running, unix_now_ms())
            .await;
        let result = find_orphan_files_internal(
            task.id.clone(),
            PathBuf::from(task.source.clone()),
            PathBuf::from(task.target.clone()),
            exclude_patterns,
            save_rule,
            &state_for_job,
            Some(cancel_token.clone()),
        )
        .await;
        state_for_job
            .mcp_jobs
            .detach_cancel_token(&job_id_for_job)
            .await;

        match result {
            Ok(result) => {
                if let Ok(json) = serde_json::to_value(result) {
                    state_for_job
                        .mcp_jobs
                        .complete_job(&job_id_for_job, json, unix_now_ms())
                        .await;
                } else {
                    state_for_job
                        .mcp_jobs
                        .fail_job(
                            &job_id_for_job,
                            "Failed to serialize orphan scan result".to_string(),
                            unix_now_ms(),
                        )
                        .await;
                }
            }
            Err(error) => {
                if cancel_token.is_cancelled() {
                    state_for_job
                        .mcp_jobs
                        .mark_cancelled(&job_id_for_job, unix_now_ms())
                        .await;
                } else {
                    state_for_job
                        .mcp_jobs
                        .fail_job(&job_id_for_job, error, unix_now_ms())
                        .await;
                }
            }
        }
    });

    Ok(job_id)
}

async fn handle_control_plane_request(
    request: ControlPlaneRequest,
    app: tauri::AppHandle,
    state: AppState,
) -> ControlPlaneResponse {
    let request_id = request.request_id.clone();
    if let Err(error) = validate_control_plane_auth(&request, &state) {
        return ControlPlaneResponse::error(request_id, "unauthorized", error);
    }
    let response = match request.method.as_str() {
        "syncwatcher_get_settings" => current_settings_snapshot(&app, &state)
            .await
            .map(|settings| serde_json::json!({ "settings": settings })),
        "syncwatcher_update_settings" => {
            let updates = serde_json::from_value::<McpSettingsPatch>(request.params.clone())
                .map_err(|error| format!("Invalid settings payload: {error}"));
            match updates {
                Ok(updates) => {
                    let updates: UpdateSettingsPayload = updates.into();
                    let mut settings = match state.config_store.load_settings() {
                        Ok(settings) => settings,
                        Err(error) => {
                            return ControlPlaneResponse::error(
                                request_id,
                                "load_failed",
                                config_store_error_to_string(error),
                            )
                        }
                    };
                    updates.apply_to(&mut settings);
                    match validate_settings_record(&settings) {
                        Ok(()) => match state.config_store.save_settings(&settings) {
                            Ok(()) => {
                                emit_config_store_changed(&app, &["settings"]);
                                let apply_result =
                                    apply_canonical_config_to_runtime(app.clone(), state.clone())
                                        .await;
                                if let Err(error) = apply_result {
                                    Err(error)
                                } else {
                                    let snapshot = match current_settings_snapshot(&app, &state)
                                        .await
                                    {
                                        Ok(settings) => serde_json::json!({ "settings": settings }),
                                        Err(error) => {
                                            return ControlPlaneResponse::error(
                                                request_id,
                                                "request_failed",
                                                error,
                                            );
                                        }
                                    };
                                    if !settings.mcp_enabled {
                                        if let Err(error) =
                                            stop_control_plane_listener(state.clone()).await
                                        {
                                            return ControlPlaneResponse::error(
                                                request_id,
                                                "request_failed",
                                                error,
                                            );
                                        }
                                    }
                                    Ok(snapshot)
                                }
                            }
                            Err(error) => Err(config_store_error_to_string(error)),
                        },
                        Err(error) => Err(error),
                    }
                }
                Err(error) => Err(error),
            }
        }
        "syncwatcher_list_sync_tasks" => state
            .config_store
            .load_tasks()
            .map_err(config_store_error_to_string)
            .map(|tasks| serde_json::json!({ "tasks": tasks })),
        "syncwatcher_get_sync_task" => {
            let params = serde_json::from_value::<TaskIdParams>(request.params.clone())
                .map_err(|error| format!("Invalid task id payload: {error}"));
            match params {
                Ok(params) => get_sync_task_internal_json(&params.task_id, &state).await,
                Err(error) => Err(error),
            }
        }
        "syncwatcher_create_sync_task" => {
            let task = serde_json::from_value::<NewSyncTaskRecord>(request.params.clone())
                .map_err(|error| format!("Invalid sync task payload: {error}"));
            match task {
                Ok(task) => {
                    let generated_id = format!(
                        "task-{}-{}",
                        unix_now_ms(),
                        state.mcp_job_seq.fetch_add(1, Ordering::SeqCst) + 1
                    );
                    let task = build_sync_task_record(generated_id, task)
                        .map_err(config_store_error_to_string);
                    match task {
                        Ok(task) => {
                            match create_sync_task_internal(task, None, None, Some(&app), &state)
                                .await
                            {
                                Ok(task) => Ok(serde_json::json!({ "task": task })),
                                Err(error) => Err(error),
                            }
                        }
                        Err(error) => Err(error),
                    }
                }
                Err(error) => Err(error),
            }
        }
        "syncwatcher_update_sync_task" => {
            let update = serde_json::from_value::<UpdateSyncTaskRequest>(request.params.clone())
                .map_err(|error| format!("Invalid sync task payload: {error}"));
            match update {
                Ok(update) => {
                    match patch_sync_task_internal(update, None, None, app.clone(), &state).await {
                        Ok(task) => Ok(serde_json::json!({ "task": task })),
                        Err(error) => Err(error),
                    }
                }
                Err(error) => Err(error),
            }
        }
        "syncwatcher_delete_sync_task" => {
            let params = serde_json::from_value::<TaskIdParams>(request.params.clone())
                .map_err(|error| format!("Invalid task id payload: {error}"));
            match params {
                Ok(params) => {
                    match delete_sync_task_internal(params.task_id, app.clone(), &state).await {
                        Ok(deleted) => Ok(serde_json::json!({ "deleted": deleted })),
                        Err(error) => Err(error),
                    }
                }
                Err(error) => Err(error),
            }
        }
        "syncwatcher_start_dry_run" => {
            let params = serde_json::from_value::<TaskIdParams>(request.params.clone())
                .map_err(|error| format!("Invalid task id payload: {error}"));
            match params {
                Ok(params) => spawn_mcp_dry_run_job(params.task_id, app.clone(), state.clone())
                    .await
                    .map(|job_id| serde_json::json!({ "jobId": job_id })),
                Err(error) => Err(error),
            }
        }
        "syncwatcher_start_sync" => {
            let params = serde_json::from_value::<TaskIdParams>(request.params.clone())
                .map_err(|error| format!("Invalid task id payload: {error}"));
            match params {
                Ok(params) => spawn_mcp_sync_job(params.task_id, app.clone(), state.clone())
                    .await
                    .map(|job_id| serde_json::json!({ "jobId": job_id })),
                Err(error) => Err(error),
            }
        }
        "syncwatcher_start_orphan_scan" => {
            let params = serde_json::from_value::<TaskIdParams>(request.params.clone())
                .map_err(|error| format!("Invalid task id payload: {error}"));
            match params {
                Ok(params) => spawn_mcp_orphan_scan_job(params.task_id, state.clone())
                    .await
                    .map(|job_id| serde_json::json!({ "jobId": job_id })),
                Err(error) => Err(error),
            }
        }
        "syncwatcher_get_job" => {
            let params = serde_json::from_value::<serde_json::Value>(request.params.clone())
                .map_err(|error| format!("Invalid job payload: {error}"));
            match params {
                Ok(params) => {
                    let job_id = params
                        .get("jobId")
                        .and_then(|value| value.as_str())
                        .ok_or_else(|| "jobId is required".to_string());
                    match job_id {
                        Ok(job_id) => state
                            .mcp_jobs
                            .get_job(job_id)
                            .await
                            .map(|job| serde_json::json!({ "job": job }))
                            .ok_or_else(|| format!("Job not found: {job_id}")),
                        Err(error) => Err(error),
                    }
                }
                Err(error) => Err(error),
            }
        }
        "syncwatcher_cancel_job" => {
            let params = serde_json::from_value::<serde_json::Value>(request.params.clone())
                .map_err(|error| format!("Invalid job payload: {error}"));
            match params {
                Ok(params) => {
                    let job_id = params
                        .get("jobId")
                        .and_then(|value| value.as_str())
                        .ok_or_else(|| "jobId is required".to_string());
                    match job_id {
                        Ok(job_id) => state
                            .mcp_jobs
                            .cancel_job(job_id, unix_now_ms())
                            .await
                            .then_some(serde_json::json!({ "cancelled": true }))
                            .ok_or_else(|| format!("Job not found or not cancellable: {job_id}")),
                        Err(error) => Err(error),
                    }
                }
                Err(error) => Err(error),
            }
        }
        "syncwatcher_get_runtime_state" => Ok(serde_json::json!({
            "runtimeState": runtime_get_state_internal(&state).await
        })),
        "syncwatcher_list_removable_volumes" => {
            get_removable_volumes().map(|volumes| serde_json::json!({ "volumes": volumes }))
        }
        _ => Err(format!(
            "Unsupported control-plane method: {}",
            request.method
        )),
    };

    match response {
        Ok(result) => ControlPlaneResponse::ok(request_id, result),
        Err(error) => ControlPlaneResponse::error(request_id, "request_failed", error),
    }
}

async fn get_sync_task_internal_json(
    task_id: &str,
    state: &AppState,
) -> Result<serde_json::Value, String> {
    input_validation::validate_task_id(task_id).map_err(|e| e.to_string())?;
    let tasks = state
        .config_store
        .load_tasks()
        .map_err(config_store_error_to_string)?;
    let task = tasks
        .into_iter()
        .find(|task| task.id == task_id)
        .ok_or_else(|| format!("Sync task not found: {task_id}"))?;
    Ok(serde_json::json!({ "task": task }))
}

async fn create_sync_task_internal(
    task: SyncTaskRecord,
    source_credential: Option<NetworkCredentialPayload>,
    target_credential: Option<NetworkCredentialPayload>,
    app: Option<&tauri::AppHandle>,
    state: &AppState,
) -> Result<SyncTaskRecord, String> {
    let mut task = normalize_sync_task_record(task).map_err(config_store_error_to_string)?;
    ensure_task_save_rule_exists(&task, state)?;
    validate_strict_recurring_schedule_ids(&task.recurring_schedules).map_err(|message| {
        config_store_error_to_string(ConfigStoreError::ValidationError { message })
    })?;
    validate_guided_preset_compatible_schedules(&task.recurring_schedules).map_err(|message| {
        config_store_error_to_string(ConfigStoreError::ValidationError { message })
    })?;
    let current_volumes = DiskMonitor::new()
        .list_volumes()
        .map_err(|error| format!("Failed to list mounted volumes: {error}"))?;
    refresh_uuid_source_identity(&mut task, &current_volumes);
    input_validation::validate_task_id(&task.id).map_err(|e| e.to_string())?;
    let mut tasks = state
        .config_store
        .load_tasks()
        .map_err(config_store_error_to_string)?;
    if tasks.iter().any(|existing| existing.id == task.id) {
        return Err(format!("Sync task already exists: {}", task.id));
    }
    tasks.push(task.clone());
    validate_sync_task_records(&tasks)?;
    let previous_tasks = tasks
        .iter()
        .filter(|existing| existing.id != task.id)
        .cloned()
        .collect::<Vec<_>>();
    let keychain_operations = build_keychain_credential_operations(
        &task.id,
        None,
        Some(&task),
        source_credential,
        target_credential,
    )?;
    state
        .config_store
        .save_tasks(&tasks)
        .map_err(config_store_error_to_string)?;
    if let Err(error) = apply_keychain_credential_operations(&task.id, &keychain_operations) {
        if let Err(rollback_error) = state.config_store.save_tasks(&previous_tasks) {
            return Err(format!(
                "{error}; task persistence rolled back failed: {}",
                config_store_error_to_string(rollback_error)
            ));
        }
        return Err(error);
    }
    if let Some(app) = app {
        emit_config_store_changed(app, &["syncTasks"]);
        let _ = apply_canonical_config_to_runtime(app.clone(), state.clone()).await?;
    }
    Ok(task)
}

fn recurring_schedule_history_maintenance_failures(
    task: &SyncTaskRecord,
    previous_schedule_ids: &HashSet<String>,
    state: &AppState,
) -> Vec<String> {
    let next_schedule_ids: HashSet<String> = task
        .recurring_schedules
        .iter()
        .map(|schedule| schedule.id.clone())
        .collect();
    let mut failures = Vec::new();

    if previous_schedule_ids != &next_schedule_ids {
        let deleted_schedule_ids: Vec<String> = previous_schedule_ids
            .difference(&next_schedule_ids)
            .cloned()
            .collect();
        if let Err(error) = state
            .recurring_schedule_history_store
            .remove_deleted_schedule_history(&task.id, &next_schedule_ids)
        {
            let deleted_label = if deleted_schedule_ids.is_empty() {
                "none".to_string()
            } else {
                deleted_schedule_ids.join(", ")
            };
            failures.push(format!(
                "Recurring schedule history cleanup warning for task '{}' deletedSchedules=[{}]: {}",
                task.id, deleted_label, error
            ));
        }
    }

    for schedule in &task.recurring_schedules {
        if let Err(error) = state.recurring_schedule_history_store.truncate_history(
            &task.id,
            &schedule.id,
            schedule.retention_count,
        ) {
            failures.push(format!(
                "Recurring schedule history retention maintenance warning for task '{}' schedule '{}': {}",
                task.id, schedule.id, error
            ));
        }
    }

    failures
}

#[cfg(test)]
fn persist_patched_sync_task_and_collect_history_warnings(
    update: UpdateSyncTaskRequest,
    state: &AppState,
) -> Result<(SyncTaskRecord, Vec<String>), String> {
    let (task, warnings, tasks) =
        prepare_patched_sync_task_and_collect_history_warnings(update, state)?;
    state
        .config_store
        .save_tasks(&tasks)
        .map_err(config_store_error_to_string)?;

    Ok((task, warnings))
}

fn prepare_patched_sync_task_and_collect_history_warnings(
    update: UpdateSyncTaskRequest,
    state: &AppState,
) -> Result<(SyncTaskRecord, Vec<String>, Vec<SyncTaskRecord>), String> {
    input_validation::validate_task_id(&update.task_id).map_err(|e| e.to_string())?;
    let mut tasks = state
        .config_store
        .load_tasks()
        .map_err(config_store_error_to_string)?;
    let Some(index) = tasks
        .iter()
        .position(|existing| existing.id == update.task_id)
    else {
        return Err(format!("Sync task not found: {}", update.task_id));
    };
    let previous_schedule_ids: HashSet<String> = tasks[index]
        .recurring_schedules
        .iter()
        .map(|schedule| schedule.id.clone())
        .collect();
    let mut task = apply_sync_task_update(tasks[index].clone(), &update)
        .map_err(config_store_error_to_string)?;
    let current_volumes = DiskMonitor::new()
        .list_volumes()
        .map_err(|error| format!("Failed to list mounted volumes: {error}"))?;
    refresh_uuid_source_identity(&mut task, &current_volumes);
    tasks[index] = task.clone();
    validate_sync_task_records(&tasks)?;
    Ok((
        task.clone(),
        recurring_schedule_history_maintenance_failures(&task, &previous_schedule_ids, state),
        tasks,
    ))
}

fn build_keychain_credential_operations(
    task_id: &str,
    previous_task: Option<&SyncTaskRecord>,
    next_task: Option<&SyncTaskRecord>,
    source_credential: Option<NetworkCredentialPayload>,
    target_credential: Option<NetworkCredentialPayload>,
) -> Result<Vec<KeychainCredentialOperation>, String> {
    let mut operations = Vec::new();
    if let Some(operation) = build_keychain_credential_operation(
        task_id,
        NetworkMountRole::Source,
        previous_task.and_then(|task| task.source_network_mount.as_ref()),
        next_task.and_then(|task| task.source_network_mount.as_ref()),
        source_credential,
    )? {
        operations.push(operation);
    }
    if let Some(operation) = build_keychain_credential_operation(
        task_id,
        NetworkMountRole::Target,
        previous_task.and_then(|task| task.target_network_mount.as_ref()),
        next_task.and_then(|task| task.target_network_mount.as_ref()),
        target_credential,
    )? {
        operations.push(operation);
    }
    Ok(operations)
}

fn plan_keychain_credential_action<'a>(
    previous_mount: Option<&NetworkMountRecord>,
    next_mount: Option<&NetworkMountRecord>,
    credential: Option<&'a NetworkCredentialPayload>,
) -> (KeychainCredentialAction, Option<&'a str>) {
    if next_mount.is_none() {
        return if previous_mount.is_some() {
            (KeychainCredentialAction::DeleteExisting, None)
        } else {
            (KeychainCredentialAction::KeepExisting, None)
        };
    }

    let password = credential.and_then(|payload| payload.password.as_deref());
    if let Some(password) = password {
        if !password.is_empty() {
            return (KeychainCredentialAction::StoreNew, Some(password));
        }
    }

    (KeychainCredentialAction::KeepExisting, None)
}

fn build_keychain_credential_operation(
    task_id: &str,
    role: NetworkMountRole,
    previous_mount: Option<&NetworkMountRecord>,
    next_mount: Option<&NetworkMountRecord>,
    credential: Option<NetworkCredentialPayload>,
) -> Result<Option<KeychainCredentialOperation>, String> {
    let (action, password) =
        plan_keychain_credential_action(previous_mount, next_mount, credential.as_ref());
    if action == KeychainCredentialAction::KeepExisting {
        return Ok(None);
    }

    let previous_secret = network_mount::read_password(task_id, role)?;
    Ok(Some(KeychainCredentialOperation {
        role,
        action,
        new_password: password.map(ToString::to_string),
        previous_secret,
    }))
}

fn apply_keychain_credential_operation(
    task_id: &str,
    operation: &KeychainCredentialOperation,
) -> Result<(), String> {
    match operation.action {
        KeychainCredentialAction::KeepExisting => Ok(()),
        KeychainCredentialAction::DeleteExisting => {
            network_mount::delete_password(task_id, operation.role)
        }
        KeychainCredentialAction::StoreNew => network_mount::store_password(
            task_id,
            operation.role,
            operation.new_password.as_deref(),
        ),
    }
}

fn rollback_keychain_credential_operation(
    task_id: &str,
    operation: &KeychainCredentialOperation,
) -> Result<(), String> {
    match operation.previous_secret.as_deref() {
        Some(secret) => network_mount::store_password(task_id, operation.role, Some(secret)),
        None => network_mount::delete_password(task_id, operation.role),
    }
}

fn apply_keychain_credential_operations(
    task_id: &str,
    operations: &[KeychainCredentialOperation],
) -> Result<(), String> {
    let mut applied_indices: Vec<usize> = Vec::new();

    for (index, operation) in operations.iter().enumerate() {
        if let Err(error) = apply_keychain_credential_operation(task_id, operation) {
            let mut rollback_failures = Vec::new();
            for applied_index in applied_indices.into_iter().rev() {
                if let Err(rollback_error) =
                    rollback_keychain_credential_operation(task_id, &operations[applied_index])
                {
                    rollback_failures.push(format!(
                        "{}: {}",
                        operations[applied_index].role.as_str(),
                        rollback_error
                    ));
                }
            }

            if rollback_failures.is_empty() {
                return Err(error);
            }

            return Err(format!(
                "{error}; keychain rollback failed: {}",
                rollback_failures.join(", ")
            ));
        }
        applied_indices.push(index);
    }

    Ok(())
}

async fn patch_sync_task_internal_core(
    update: UpdateSyncTaskRequest,
    source_credential: Option<NetworkCredentialPayload>,
    target_credential: Option<NetworkCredentialPayload>,
    state: &AppState,
) -> Result<(SyncTaskRecord, Vec<String>), String> {
    let previous_task = load_sync_task_by_id(&update.task_id, state).await?;
    let previous_tasks = state
        .config_store
        .read_tasks()
        .map_err(config_store_error_to_string)?;
    let (task, warnings, next_tasks) =
        prepare_patched_sync_task_and_collect_history_warnings(update, state)?;
    ensure_task_save_rule_exists(&task, state)?;
    let keychain_operations = build_keychain_credential_operations(
        &task.id,
        Some(&previous_task),
        Some(&task),
        source_credential,
        target_credential,
    )?;
    clear_copy_history_if_target_changed(&task, Some(&previous_task.target), state)?;
    state
        .config_store
        .save_tasks(&next_tasks)
        .map_err(config_store_error_to_string)?;
    if let Err(error) = apply_keychain_credential_operations(&task.id, &keychain_operations) {
        if let Err(rollback_error) = state.config_store.save_tasks(&previous_tasks) {
            return Err(format!(
                "{error}; task persistence rolled back failed: {}",
                config_store_error_to_string(rollback_error)
            ));
        }
        return Err(error);
    }
    Ok((task, warnings))
}

async fn patch_sync_task_internal(
    update: UpdateSyncTaskRequest,
    source_credential: Option<NetworkCredentialPayload>,
    target_credential: Option<NetworkCredentialPayload>,
    app: tauri::AppHandle,
    state: &AppState,
) -> Result<SyncTaskRecord, String> {
    let (task, warnings) =
        patch_sync_task_internal_core(update, source_credential, target_credential, state).await?;
    clear_dry_run_artifact(&task.id, state).await;
    for message in warnings {
        state.log_manager.log_with_category_and_event(
            "warning",
            &message,
            Some(task.id.clone()),
            LogCategory::Other,
            Some(&app),
        );
    }
    emit_config_store_changed(&app, &["syncTasks"]);
    let _ = apply_canonical_config_to_runtime(app.clone(), state.clone()).await?;
    Ok(task)
}

fn delete_sync_task_internal_core(task_id: &str, state: &AppState) -> Result<bool, String> {
    input_validation::validate_task_id(task_id).map_err(|e| e.to_string())?;
    let mut tasks = state
        .config_store
        .load_tasks()
        .map_err(config_store_error_to_string)?;
    let before_len = tasks.len();
    let previous_tasks = tasks.clone();
    tasks.retain(|task| task.id != task_id);
    let deleted = tasks.len() != before_len;
    if deleted {
        let previous_task = previous_tasks
            .iter()
            .find(|task| task.id == task_id)
            .cloned();
        let keychain_operations = build_keychain_credential_operations(
            task_id,
            previous_task.as_ref(),
            None,
            None,
            None,
        )?;
        state
            .config_store
            .save_tasks(&tasks)
            .map_err(config_store_error_to_string)?;
        if let Err(error) = apply_keychain_credential_operations(task_id, &keychain_operations) {
            if let Err(rollback_error) = state.config_store.save_tasks(&previous_tasks) {
                return Err(format!(
                    "{error}; task persistence rolled back failed: {}",
                    config_store_error_to_string(rollback_error)
                ));
            }
            return Err(error);
        }
    }
    Ok(deleted)
}

async fn delete_sync_task_internal(
    task_id: String,
    app: tauri::AppHandle,
    state: &AppState,
) -> Result<bool, String> {
    let deleted = delete_sync_task_internal_core(&task_id, state)?;
    if deleted {
        clear_dry_run_artifact(&task_id, state).await;
        // 작업은 이미 지워졌다. 복사 기록은 다른 정리의 실패와 상관없이 먼저 지우고,
        // 못 지워도 삭제 알림과 런타임 반영은 이어 간다.
        if let Err(error) = state.copy_history_store.clear(&task_id) {
            state.log_manager.log(
                "warning",
                &format!("Failed to clear copy history of deleted task: {error}"),
                Some(task_id.clone()),
            );
        }
        state
            .recurring_schedule_history_store
            .clear_all_task_history(&task_id)?;
        emit_config_store_changed(&app, &["syncTasks"]);
        let _ = apply_canonical_config_to_runtime(app.clone(), state.clone()).await?;
    }
    Ok(deleted)
}

#[derive(
    Debug, Copy, Clone, serde::Serialize, serde::Deserialize, schemars::JsonSchema, Default,
)]
#[serde(rename_all = "lowercase")]
pub enum DataUnitSystem {
    #[default]
    Binary,
    Decimal,
}

pub fn format_bytes(bytes: u64) -> String {
    format_bytes_with_unit(bytes, DataUnitSystem::Binary)
}

pub fn format_bytes_with_unit(bytes: u64, unit_system: DataUnitSystem) -> String {
    let (base, units): (f64, &[&str]) = match unit_system {
        DataUnitSystem::Binary => (1024.0, &["B", "KiB", "MiB", "GiB", "TiB", "PiB"]),
        DataUnitSystem::Decimal => (1000.0, &["B", "KB", "MB", "GB", "TB", "PB"]),
    };

    if bytes < base as u64 {
        return format!("{} B", format_number(bytes));
    }

    let exp = ((bytes as f64).ln() / base.ln()).floor() as usize;
    let unit_index = exp.min(units.len() - 1);
    let value = bytes as f64 / base.powi(unit_index as i32);
    format!("{value:.2} {}", units[unit_index])
}

pub fn format_number(n: u64) -> String {
    let s = n.to_string();
    let mut result = String::new();
    for (count, c) in s.chars().rev().enumerate() {
        if count > 0 && count % 3 == 0 {
            result.push(',');
        }
        result.push(c);
    }
    result.chars().rev().collect()
}

/// Mac 알림 센터에 알림을 보냅니다.
#[tauri::command]
async fn send_notification(
    title: String,
    body: String,
    app: tauri::AppHandle,
) -> Result<(), String> {
    use tauri_plugin_notification::NotificationExt;

    app.notification()
        .builder()
        .title(&title)
        .body(&body)
        .show()
        .map_err(|e| format!("알림 전송 실패: {}", e))?;

    Ok(())
}

#[tauri::command]
async fn hide_to_background(app: tauri::AppHandle) -> Result<(), String> {
    if let Some(window) = app.get_webview_window("main") {
        window.hide().map_err(|e| e.to_string())?;
    }

    #[cfg(target_os = "macos")]
    {
        app.set_activation_policy(tauri::ActivationPolicy::Accessory)
            .map_err(|e| e.to_string())?;
    }

    Ok(())
}

/// 팝업이 떴을 때 창이 백그라운드(숨김/최소화/비활성)라면 앞으로 가져오고
/// Dock 아이콘을 바운스시킨다. 이미 포커스된 창이면 아무것도 하지 않는다.
#[tauri::command]
async fn request_dialog_attention(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
) -> Result<(), String> {
    bring_dialog_to_front(&app, &window)
}

fn bring_dialog_to_front<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    window: &tauri::WebviewWindow<R>,
) -> Result<(), String> {
    let is_visible = window.is_visible().unwrap_or(false);
    let is_minimized = window.is_minimized().unwrap_or(false);
    let is_focused = window.is_focused().unwrap_or(false);
    if is_visible && !is_minimized && is_focused {
        return Ok(());
    }

    // Accessory 상태에서는 Dock 아이콘이 없으므로 먼저 일반 앱으로 복원한다.
    #[cfg(target_os = "macos")]
    {
        app.set_activation_policy(tauri::ActivationPolicy::Regular)
            .map_err(|e| e.to_string())?;
        app.show().map_err(|e| e.to_string())?;
    }

    // macOS의 show()도 창을 활성화할 수 있으므로 표시/포커스보다 먼저 요청한다.
    let attention_result = window
        .request_user_attention(Some(tauri::UserAttentionType::Critical))
        .map_err(|e| e.to_string());
    window.show().map_err(|e| e.to_string())?;
    window.unminimize().map_err(|e| e.to_string())?;
    window.set_focus().map_err(|e| e.to_string())?;
    attention_result
}

#[tauri::command]
async fn quit_app(
    app: tauri::AppHandle,
    exit_control: tauri::State<'_, AppExitControl>,
) -> Result<(), String> {
    exit_control.allow_force_exit.store(true, Ordering::SeqCst);
    app.exit(0);
    Ok(())
}

pub(crate) fn has_autostart_arg<I, S>(args: I) -> bool
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    args.into_iter()
        .any(|arg| arg.as_ref() == OsStr::new(AUTOSTART_ARG))
}

pub(crate) fn owner_license_debug_token_from_args<I, S>(args: I) -> Option<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    args.into_iter().find_map(|arg| {
        let value = arg.as_ref().to_string_lossy();
        value
            .strip_prefix(OWNER_LICENSE_DEBUG_ARG_PREFIX)
            .map(str::trim)
            .filter(|token| !token.is_empty())
            .map(ToOwned::to_owned)
    })
}

fn owner_license_debug_token() -> Option<String> {
    owner_license_debug_token_from_args(std::env::args_os())
}

fn owner_license_debug_marker_path(app: &AppHandle) -> Result<PathBuf, String> {
    config_store::app_support_dir_for_app(app)
        .map(|path| path.join(OWNER_LICENSE_DEBUG_MARKER_FILE))
        .map_err(config_store_error_to_string)
}

fn owner_license_debug_access_for_app(app: &AppHandle) -> Result<OwnerLicenseDebugAccess, String> {
    let token = owner_license_debug_token()
        .ok_or_else(|| "Owner license debug launch token not provided.".to_string())?;
    let marker_path = owner_license_debug_marker_path(app)?;
    let expected = std::fs::read_to_string(&marker_path)
        .map_err(|_| "Owner license debug marker file not found.".to_string())?;
    let expected = expected.trim();
    if expected.is_empty() {
        return Err("Owner license debug marker file is empty.".to_string());
    }
    if expected != token {
        return Err("Owner license debug token mismatch.".to_string());
    }
    Ok(OwnerLicenseDebugAccess { marker_path })
}

fn is_autostart_launch() -> bool {
    has_autostart_arg(std::env::args_os())
}

pub(crate) fn decide_autostart_launch(
    argv_present: bool,
    autolaunch_enabled: Result<bool, String>,
) -> AutostartLaunchDecision {
    if !argv_present {
        return AutostartLaunchDecision {
            argv_present,
            autolaunch_enabled: None,
            hidden_start_accepted: false,
            reject_reason: None,
            status_error: None,
        };
    }

    match autolaunch_enabled {
        Ok(true) => AutostartLaunchDecision {
            argv_present,
            autolaunch_enabled: Some(true),
            hidden_start_accepted: true,
            reject_reason: None,
            status_error: None,
        },
        Ok(false) => AutostartLaunchDecision {
            argv_present,
            autolaunch_enabled: Some(false),
            hidden_start_accepted: false,
            reject_reason: Some("launch_at_login_disabled"),
            status_error: None,
        },
        Err(error) => AutostartLaunchDecision {
            argv_present,
            autolaunch_enabled: None,
            hidden_start_accepted: false,
            reject_reason: Some("launch_at_login_status_unavailable"),
            status_error: Some(error),
        },
    }
}

fn log_autostart_launch_provenance(decision: &AutostartLaunchDecision) {
    let autolaunch_enabled = decision
        .autolaunch_enabled
        .map(|enabled| enabled.to_string())
        .unwrap_or_else(|| "unknown".to_string());
    let reject_reason = decision.reject_reason.unwrap_or("none");

    if let Some(error) = &decision.status_error {
        eprintln!(
            "[Autostart] argv_present={} autolaunch_enabled={} hidden_start={} reject_reason={} status_error={}",
            decision.argv_present,
            autolaunch_enabled,
            decision.hidden_start_status(),
            reject_reason,
            error
        );
    } else {
        eprintln!(
            "[Autostart] argv_present={} autolaunch_enabled={} hidden_start={} reject_reason={}",
            decision.argv_present,
            autolaunch_enabled,
            decision.hidden_start_status(),
            reject_reason
        );
    }
}

fn restore_main_window(app: &AppHandle) {
    let Some(window) = app.get_webview_window("main") else {
        eprintln!("[App] Main window not found");
        return;
    };

    #[cfg(target_os = "macos")]
    {
        if let Err(err) = app.set_activation_policy(tauri::ActivationPolicy::Regular) {
            eprintln!("[App] Failed to set activation policy: {}", err);
        }
    }

    if let Err(err) = window.show() {
        eprintln!("[App] Failed to show main window: {}", err);
    }
    if let Err(err) = window.unminimize() {
        eprintln!("[App] Failed to unminimize main window: {}", err);
    }
    if let Err(err) = window.set_focus() {
        eprintln!("[App] Failed to focus main window: {}", err);
    }
}

fn should_include_check_for_updates_menu(
    distribution_channel: distribution::DistributionChannel,
) -> bool {
    distribution::channel_policy(distribution_channel).can_self_update
}

fn build_app_menu<R: tauri::Runtime>(
    app: &tauri::App<R>,
    distribution_channel: distribution::DistributionChannel,
) -> tauri::Result<tauri::menu::Menu<R>> {
    use tauri::menu::{AboutMetadataBuilder, MenuBuilder, SubmenuBuilder};

    let about_metadata = AboutMetadataBuilder::new()
        .name(Some("SyncWatcher"))
        .version(Some(env!("CARGO_PKG_VERSION")))
        .build();

    let mut app_menu = SubmenuBuilder::new(app, "SyncWatcher")
        .about(Some(about_metadata))
        .separator();

    if should_include_check_for_updates_menu(distribution_channel) {
        app_menu = app_menu
            .text(APP_CHECK_FOR_UPDATES_MENU_ID, "Check for Updates…")
            .separator();
    }

    let app_menu = app_menu
        .services()
        .separator()
        .hide()
        .hide_others()
        .show_all()
        .separator()
        .quit()
        .build()?;

    let edit_menu = SubmenuBuilder::new(app, "Edit")
        .undo()
        .redo()
        .separator()
        .cut()
        .copy()
        .paste()
        .select_all()
        .build()?;

    let window_menu = SubmenuBuilder::new(app, "Window")
        .minimize()
        .fullscreen()
        .separator()
        .close_window()
        .build()?;

    MenuBuilder::new(app)
        .item(&app_menu)
        .item(&edit_menu)
        .item(&window_menu)
        .build()
}

fn adjust_window_if_mostly_offscreen(window: &WebviewWindow) -> tauri::Result<()> {
    let window_position = window.outer_position()?;
    let window_size = window.outer_size()?;
    let monitors = window.available_monitors()?;

    if monitors.is_empty() || window_size.width == 0 || window_size.height == 0 {
        return Ok(());
    }

    let window_left = i64::from(window_position.x);
    let window_top = i64::from(window_position.y);
    let window_right = window_left + i64::from(window_size.width);
    let window_bottom = window_top + i64::from(window_size.height);
    let window_area = u64::from(window_size.width) * u64::from(window_size.height);

    let mut max_visible_area: u64 = 0;
    let mut position_inside_any_work_area = false;

    for monitor in &monitors {
        let work_area = monitor.work_area();
        let area_left = i64::from(work_area.position.x);
        let area_top = i64::from(work_area.position.y);
        let area_right = area_left + i64::from(work_area.size.width);
        let area_bottom = area_top + i64::from(work_area.size.height);

        if window_left >= area_left
            && window_left < area_right
            && window_top >= area_top
            && window_top < area_bottom
        {
            position_inside_any_work_area = true;
        }

        let visible_width = (window_right.min(area_right) - window_left.max(area_left)).max(0);
        let visible_height = (window_bottom.min(area_bottom) - window_top.max(area_top)).max(0);
        let visible_area = (visible_width as u64) * (visible_height as u64);

        if visible_area > max_visible_area {
            max_visible_area = visible_area;
        }
    }

    let visible_ratio = max_visible_area as f64 / window_area as f64;
    let should_reposition = !position_inside_any_work_area || visible_ratio < 0.5;

    if !should_reposition {
        return Ok(());
    }

    let target_monitor = window
        .current_monitor()?
        .or(window.primary_monitor()?)
        .or_else(|| monitors.first().cloned());

    if let Some(monitor) = target_monitor {
        let new_width = ((monitor.work_area().size.width as f64) * 0.4).round() as u32;
        let new_height = ((monitor.work_area().size.height as f64) * 0.7).round() as u32;
        window.set_size(Size::Physical(PhysicalSize::new(
            new_width.max(320),
            new_height.max(200),
        )))?;
        window.center()?;
    }

    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let context = tauri::generate_context!();
    let context_identifier = context.config().identifier.clone();
    let shared_log_manager = Arc::new(LogManager::new(DEFAULT_MAX_LOG_LINES));
    let setup_log_manager = shared_log_manager.clone();
    let managed_log_manager = shared_log_manager;
    let managed_config_store = Arc::new(ConfigStore::from_config_dir(
        config_store::config_dir_for_identifier(&context_identifier)
            .expect("failed to resolve SyncWatcher config directory"),
    ));
    let managed_recurring_history_store = Arc::new(RecurringScheduleHistoryStore::new(
        config_store::app_support_dir_for_identifier(&context_identifier)
            .expect("failed to resolve SyncWatcher app support directory"),
    ));
    let managed_copy_history_store = Arc::new(CopyHistoryStore::new(
        config_store::app_support_dir_for_identifier(&context_identifier)
            .expect("failed to resolve SyncWatcher app support directory"),
    ));
    let autostart_args = vec![AUTOSTART_ARG];
    let distribution_channel =
        distribution::distribution_channel_for_identifier(&context_identifier);

    let mut builder = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_fs::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_autostart::init(
            MacosLauncher::LaunchAgent,
            Some(autostart_args),
        ))
        .plugin(tauri_plugin_window_state::Builder::default().build())
        .plugin(tauri_plugin_process::init())
        .on_menu_event(|app, event| {
            eprintln!("[App] Menu event: {}", event.id.as_ref());
            let menu_id = event.id.as_ref().to_ascii_lowercase();
            if event.id.as_ref() == APP_CHECK_FOR_UPDATES_MENU_ID {
                let can_self_update = distribution::channel_policy(
                    distribution::detect_distribution_channel(Some(app)),
                )
                .can_self_update;
                if can_self_update {
                    let _ = app.emit(APP_CHECK_FOR_UPDATES_EVENT, ());
                }
                return;
            }
            let looks_like_quit = menu_id == "quit"
                || menu_id.ends_with("-quit")
                || menu_id.ends_with("_quit")
                || menu_id.ends_with(".quit")
                || menu_id.ends_with(":quit");

            if looks_like_quit && !menu_id.starts_with("tray_") && !menu_id.starts_with("tray-") {
                eprintln!("[App] Menu event mapped to cmd-quit");
                emit_close_requested(app, CloseRequestSource::CmdQuit);
            }
        });

    if distribution::channel_policy(distribution_channel).can_self_update {
        builder = builder.plugin(tauri_plugin_updater::Builder::new().build());
    }

    let builder = builder
        .setup(move |app| {
            app.set_menu(build_app_menu(app, distribution_channel)?)?;

            let autostart_arg_present = is_autostart_launch();
            let autostart_enabled = if autostart_arg_present {
                app.autolaunch()
                    .is_enabled()
                    .map_err(|error| error.to_string())
            } else {
                Ok(false)
            };
            let autostart_decision =
                decide_autostart_launch(autostart_arg_present, autostart_enabled);
            let should_hide_on_startup = autostart_decision.hidden_start_accepted;
            log_autostart_launch_provenance(&autostart_decision);

            if should_hide_on_startup {
                if let Some(main_window) = app.get_webview_window("main") {
                    let _ = main_window.hide();
                }

                #[cfg(target_os = "macos")]
                {
                    app.set_activation_policy(tauri::ActivationPolicy::Accessory);
                }
            }

            // 윈도우 위치 조정
            if let Some(main_window) = app.get_webview_window("main") {
                let app_handle = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(250)).await;
                    let _ = adjust_window_if_mostly_offscreen(&main_window);
                    if !should_hide_on_startup {
                        match main_window.is_visible() {
                            Ok(true) => {}
                            Ok(false) | Err(_) => restore_main_window(&app_handle),
                        }
                    }
                });
            }

            // System Tray
            {
                use tauri::menu::{Menu, MenuItem};
                use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};

                let open_i =
                    MenuItem::with_id(app, "tray_open", "SyncWatcher 열기", true, None::<&str>)?;
                let quit_i = MenuItem::with_id(app, "tray_quit", "끝내기", true, None::<&str>)?;
                let menu = Menu::with_items(app, &[&open_i, &quit_i])?;

                let mut tray_builder = TrayIconBuilder::with_id(tray_activity::MAIN_TRAY_ID)
                    .menu(&menu)
                    .show_menu_on_left_click(false)
                    .tooltip("SyncWatcher");

                if let Some(icon) = app.default_window_icon() {
                    tray_builder = tray_builder.icon(icon.clone());
                }

                tray_builder
                    .on_menu_event(|app, event| match event.id.as_ref() {
                        "tray_open" => {
                            restore_main_window(app);
                        }
                        "tray_quit" => {
                            restore_main_window(app);
                            let _ = app.emit("tray-quit-requested", ());
                        }
                        _ => {}
                    })
                    .on_tray_icon_event(|tray, event| {
                        if let TrayIconEvent::Click {
                            button: MouseButton::Left,
                            button_state: MouseButtonState::Up,
                            ..
                        } = event
                        {
                            restore_main_window(tray.app_handle());
                        }
                    })
                    .build(app)?;

                if let Some(icon) = app.default_window_icon() {
                    let state = app.state::<AppState>();
                    tray_activity::spawn_tray_activity_animator(
                        app.handle().clone(),
                        icon.clone().to_owned(),
                        state.syncing_tasks.clone(),
                        state.tray_activity_wakeup.clone(),
                    );
                }
            }

            // main window close intercept
            if let Some(main_window) = app.get_webview_window("main") {
                let app_handle = app.handle().clone();
                main_window.on_window_event(move |event| {
                    if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                        eprintln!("[App] Window close requested");
                        api.prevent_close();
                        emit_close_requested(&app_handle, CloseRequestSource::WindowClose);
                    }
                });
            }

            // /Volumes 디렉토리 감시 시작 (볼륨 마운트/언마운트 감지)
            let app_handle = app.handle().clone();
            let volume_log_manager = setup_log_manager.clone();
            std::thread::spawn(move || {
                use std::panic::{catch_unwind, AssertUnwindSafe};

                let result = catch_unwind(AssertUnwindSafe(|| {
                    use notify::{Config, RecommendedWatcher, RecursiveMode, Watcher};
                    use std::sync::mpsc::{channel, RecvTimeoutError};
                    use std::time::Duration as StdDuration;

                    let removable_mounts = || -> HashSet<String> {
                        match DiskMonitor::new().get_removable_volumes() {
                            Ok(volumes) => volumes
                                .into_iter()
                                .filter_map(|volume| {
                                    volume.mount_point.to_str().map(|path| path.to_string())
                                })
                                .collect(),
                            Err(err) => {
                                eprintln!(
                                    "[VolumesWatcher] Failed to list removable volumes: {}",
                                    err
                                );
                                HashSet::new()
                            }
                        }
                    };

                    let mut previous_removable_mounts = removable_mounts();

                    let (tx, rx) = channel();
                    let config = Config::default().with_poll_interval(StdDuration::from_secs(2));

                    let mut watcher: RecommendedWatcher = match notify::Watcher::new(tx, config) {
                        Ok(w) => w,
                        Err(e) => {
                            eprintln!("[VolumesWatcher] Failed to create watcher: {}", e);
                            return;
                        }
                    };

                    if let Err(e) = watcher.watch(
                        std::path::Path::new("/Volumes"),
                        RecursiveMode::NonRecursive,
                    ) {
                        eprintln!("[VolumesWatcher] Failed to watch /Volumes: {}", e);
                        return;
                    }

                    println!("[VolumesWatcher] Started watching /Volumes");

                    let debounce_duration = StdDuration::from_millis(500);
                    let mut emit_state = VolumeEmitDebounceState::new();
                    let volume_watch_state = app_handle.state::<AppState>().inner().clone();

                    let mut refresh_and_emit = || {
                        let current_removable_mounts = removable_mounts();
                        let (mounted, unmounted) = compute_volume_mount_diff(
                            &previous_removable_mounts,
                            &current_removable_mounts,
                        );
                        let should_reconcile = should_reconcile_runtime_watchers_for_volume_change(
                            &mounted, &unmounted,
                        );

                        for mount_path in &mounted {
                            volume_log_manager.log_with_category(
                                "info",
                                &format!("Volume mounted: {}", mount_path),
                                None,
                                LogCategory::VolumeMounted,
                            );
                        }

                        for mount_path in &unmounted {
                            volume_log_manager.log_with_category(
                                "info",
                                &format!("Volume unmounted: {}", mount_path),
                                None,
                                LogCategory::VolumeUnmounted,
                            );
                        }

                        previous_removable_mounts = current_removable_mounts;
                        if should_reconcile {
                            schedule_runtime_watch_reconcile_for_volume_change(
                                app_handle.clone(),
                                volume_watch_state.clone(),
                            );
                        }
                        let _ = app_handle.emit("volumes-changed", ());
                    };

                    loop {
                        let now = Instant::now();
                        let next_tick =
                            volume_watch_next_tick_delay(&emit_state, now, debounce_duration);

                        if let Some(delay) = next_tick {
                            if delay.is_zero() {
                                if handle_volume_watch_tick(&mut emit_state, now, debounce_duration)
                                {
                                    refresh_and_emit();
                                }
                                continue;
                            }
                        }

                        let recv_result = if let Some(delay) = next_tick {
                            rx.recv_timeout(delay)
                        } else {
                            match rx.recv() {
                                Ok(value) => Ok(value),
                                Err(_) => Err(RecvTimeoutError::Disconnected),
                            }
                        };

                        match recv_result {
                            Ok(Ok(_event)) => {
                                if handle_volume_watch_event(
                                    &mut emit_state,
                                    Instant::now(),
                                    debounce_duration,
                                ) {
                                    refresh_and_emit();
                                }
                            }
                            Ok(Err(e)) => {
                                eprintln!("[VolumesWatcher] Watch error: {}", e);
                            }
                            Err(RecvTimeoutError::Timeout) => {
                                if handle_volume_watch_tick(
                                    &mut emit_state,
                                    Instant::now(),
                                    debounce_duration,
                                ) {
                                    refresh_and_emit();
                                }
                            }
                            Err(RecvTimeoutError::Disconnected) => {
                                break;
                            }
                        }
                    }
                }));

                if let Err(e) = result {
                    let msg = if let Some(s) = e.downcast_ref::<&str>() {
                        s.to_string()
                    } else if let Some(s) = e.downcast_ref::<String>() {
                        s.clone()
                    } else {
                        "Unknown panic".to_string()
                    };
                    eprintln!("[VolumesWatcher] Thread panicked: {}", msg);
                }
            });

            let runtime_init_app = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                let state = runtime_init_app.state::<AppState>();
                if let Err(error) = apply_canonical_config_to_runtime(
                    runtime_init_app.clone(),
                    state.inner().clone(),
                )
                .await
                {
                    eprintln!("[ConfigStore] Failed to apply canonical runtime config: {error}");
                    return;
                }

                match state.config_store.load_settings() {
                    Ok(settings) => {
                        if let Err(error) = sync_control_plane_listener(
                            runtime_init_app.clone(),
                            state.inner().clone(),
                            settings.mcp_enabled,
                        )
                        .await
                        {
                            eprintln!(
                                "[ConfigStore] Failed to sync control plane listener: {error}"
                            );
                        }
                    }
                    Err(error) => {
                        eprintln!(
                            "[ConfigStore] Failed to load settings for control plane sync: {}",
                            config_store_error_to_string(error)
                        );
                    }
                }
            });

            let recurring_scheduler_app = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                let state = recurring_scheduler_app.state::<AppState>();
                let app_handle = recurring_scheduler_app.clone();
                recurring_scheduler_loop(app_handle, state.inner().clone()).await;
            });
            Ok(())
        })
        .manage(AppState {
            config_store: managed_config_store,
            log_manager: managed_log_manager,
            task_log_batch_subscriptions: Arc::new(StdMutex::new(HashMap::new())),
            task_log_batch_subscription_seq: Arc::new(AtomicU64::new(0)),
            cancel_tokens: Arc::new(RwLock::new(HashMap::new())),
            dry_run_cancel_tokens: Arc::new(RwLock::new(HashMap::new())),
            dry_running_tasks: Arc::new(RwLock::new(HashSet::new())),
            dry_run_artifacts: Arc::new(RwLock::new(HashMap::new())),
            watcher_manager: Arc::new(RwLock::new(WatcherManager::new())),
            runtime_config: Arc::new(RwLock::new(RuntimeConfigPayload::default())),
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
            recurring_schedule_history_store: managed_recurring_history_store,
            copy_history_store: managed_copy_history_store,
            recurring_scheduler_wakeup: Arc::new(Notify::new()),
            control_plane_handle: Arc::new(Mutex::new(None)),
            mcp_jobs: Arc::new(McpJobRegistry::new()),
            mcp_job_seq: Arc::new(AtomicU64::new(0)),
            security_scoped_access_manager: Arc::new(SecurityScopedAccessManager::default()),
        })
        .manage(AppExitControl::default())
        .invoke_handler(tauri::generate_handler![
            greet,
            get_app_version,
            get_settings,
            get_mcp_stdio_config_example,
            regenerate_mcp_auth_token,
            get_distribution_info,
            get_supporter_status,
            refresh_supporter_status,
            get_owner_license_debug_snapshot,
            purchase_lifetime_supporter,
            restore_lifetime_supporter,
            capture_path_access,
            capture_network_mount,
            import_legacy_channel_data,
            check_app_store_update,
            check_for_app_update,
            set_launch_at_login,
            update_settings,
            reset_settings,
            sync_dry_run,
            subscribe_task_log_batches,
            unsubscribe_task_log_batches,
            find_orphan_files,
            delete_orphan_files,
            list_conflict_review_sessions,
            get_conflict_review_session,
            open_conflict_review_window,
            resolve_conflict_items,
            close_conflict_review_session,
            get_conflict_item_preview,
            list_volumes,
            get_removable_volumes,
            resolve_path_by_uuid,
            unmount_volume,
            start_sync,
            start_sync_from_dry_run,
            list_sync_tasks,
            find_sync_task_source_recommendations,
            get_sync_task,
            create_sync_task,
            update_sync_task,
            delete_sync_task,
            list_supported_timezones,
            get_recurring_schedule_history,
            clear_recurring_schedule_history,
            list_save_rule_templates,
            create_save_rule_template,
            update_save_rule_template,
            delete_save_rule_template,
            reset_save_rule_templates,
            preview_save_rule_template,
            preview_proxy_layout,
            apply_proxy_layout,
            list_exclusion_sets,
            create_exclusion_set,
            update_exclusion_set,
            delete_exclusion_set,
            reset_exclusion_sets,
            cancel_operation,
            send_notification,
            hide_to_background,
            request_dialog_attention,
            quit_app,
            start_watch,
            stop_watch,
            get_watching_tasks,
            runtime_set_config,
            runtime_validate_tasks,
            runtime_validate_orphan_scan,
            runtime_get_state,
            set_auto_unmount_session_disabled,
            is_auto_unmount_session_disabled,
            get_app_config_dir,
            join_paths,
            read_yaml_file,
            write_yaml_file,
            read_config_store_file,
            repair_config_store_file,
            ensure_directory_exists,
            file_exists,
            open_in_editor,
            add_log,
            get_system_logs,
            get_task_logs,
            generate_licenses_report,
            license_validation::activate_license_key,
            license_validation::deactivate_license_key,
            license_validation::validate_license_key,
            license_validation::get_license_status,
        ]);

    let app = builder
        .build(context)
        .expect("error while building tauri application");

    app.run(|app_handle, event| match event {
        tauri::RunEvent::ExitRequested { code, api, .. } => {
            let allow_force_exit = app_handle
                .state::<AppExitControl>()
                .allow_force_exit
                .swap(false, Ordering::SeqCst);

            if allow_force_exit {
                return;
            }

            eprintln!(
                "[App] ExitRequested intercepted by frontend close flow (code={:?})",
                code
            );
            api.prevent_exit();
            emit_close_requested(app_handle, CloseRequestSource::CmdQuit);
        }
        #[cfg(target_os = "macos")]
        tauri::RunEvent::Reopen {
            has_visible_windows,
            ..
        } => {
            if !has_visible_windows {
                eprintln!("[App] Reopen event restoring hidden main window");
                restore_main_window(app_handle);
            }
        }
        _ => {}
    });
}
