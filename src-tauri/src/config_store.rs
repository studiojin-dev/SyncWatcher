use std::env;
use std::fs;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};

use reqwest::Url;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tauri::Manager;
use tauri_plugin_autostart::ManagerExt as _;
use tempfile::NamedTempFile;

use crate::distribution;
use crate::input_validation;
use crate::recurring::{
    normalize_recurring_schedules, validate_guided_preset_compatible_schedules,
    validate_strict_recurring_schedule_ids, RecurringScheduleRecord,
};
use crate::save_rules::{self, SaveRuleTemplateRecord};
use crate::supporter;
use crate::DataUnitSystem;

pub const APP_IDENTIFIER: &str = "dev.studiojin.syncwatcher";
pub const SETTINGS_FILE_NAME: &str = "settings.yaml";
pub const TASKS_FILE_NAME: &str = "tasks.yaml";
pub const EXCLUSION_SETS_FILE_NAME: &str = "exclusion_sets.yaml";
pub const SAVE_RULE_TEMPLATES_FILE_NAME: &str = "save_rule_templates.yaml";
pub const CONTROL_PLANE_SOCKET_FILE_NAME: &str = "syncwatcher-mcp.sock";

const APP_SUPPORT_DIR_OVERRIDE_ENV: &str = "SYNCWATCHER_APP_SUPPORT_DIR";
const DEFAULT_MAX_LOG_LINES: u32 = 10_000;
const SYSTEM_DEFAULTS_SET_ID: &str = "system-defaults";
const GIT_SET_ID: &str = "git";
const PROGRAM_SET_ID: &str = "program";
const LEGACY_PROGRAM_SET_IDS: [&str; 10] = [
    "nodejs",
    "python",
    "rust",
    "jvm-build",
    "dotnet",
    "ruby-rails",
    "php-laravel",
    "dart-flutter",
    "swift-xcode",
    "infra-terraform",
];
const RETIRED_PROGRAM_DEFAULT_PATTERNS: &[&str] = &[".env"];

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    Light,
    Dark,
    #[default]
    System,
}

/// 자동 업데이트 채널. `Beta`는 GitHub pre-release(`-beta.N`, `-rcN`)도 업데이트 후보로 포함한다.
/// Mac App Store 빌드에서는 무시된다(자체 업데이트 불가).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum UpdateChannel {
    #[default]
    Stable,
    Beta,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum CloseAction {
    #[default]
    Quit,
    Background,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum SourceType {
    Path,
    Uuid,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum SourceUuidType {
    Disk,
    Volume,
    /// 내장 SD 슬롯 카드의 CID("MID:PNM:PSN"). 카메라 포맷 후에도 유지된다.
    #[serde(rename = "sdcard")]
    SdCard,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredSettings {
    #[serde(default = "default_language")]
    pub language: String,
    #[serde(default)]
    pub theme: ThemeMode,
    #[serde(default = "default_data_unit_system")]
    pub data_unit_system: DataUnitSystem,
    #[serde(default = "default_notifications")]
    pub notifications: bool,
    #[serde(default)]
    pub state_location: String,
    #[serde(default)]
    pub state_location_bookmark: Option<String>,
    #[serde(default = "default_max_log_lines")]
    pub max_log_lines: u32,
    #[serde(default)]
    pub close_action: CloseAction,
    #[serde(default)]
    pub mcp_enabled: bool,
    #[serde(default)]
    pub mcp_auth_token: Option<String>,
    #[serde(default)]
    pub update_channel: UpdateChannel,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SettingsSnapshot {
    pub language: String,
    pub theme: ThemeMode,
    pub data_unit_system: DataUnitSystem,
    pub notifications: bool,
    pub state_location: String,
    pub state_location_bookmark: Option<String>,
    pub max_log_lines: u32,
    pub close_action: CloseAction,
    pub is_registered: bool,
    pub launch_at_login: bool,
    pub mcp_enabled: bool,
    pub update_channel: UpdateChannel,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SettingsPatch {
    pub language: Option<String>,
    pub theme: Option<ThemeMode>,
    pub data_unit_system: Option<DataUnitSystem>,
    pub notifications: Option<bool>,
    pub state_location: Option<String>,
    pub state_location_bookmark: Option<String>,
    pub max_log_lines: Option<u32>,
    pub close_action: Option<CloseAction>,
    pub mcp_enabled: Option<bool>,
    pub update_channel: Option<UpdateChannel>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct McpSettingsPatch {
    pub language: Option<String>,
    pub theme: Option<ThemeMode>,
    pub data_unit_system: Option<DataUnitSystem>,
    pub notifications: Option<bool>,
    pub close_action: Option<CloseAction>,
    pub mcp_enabled: Option<bool>,
}

impl SettingsPatch {
    pub fn apply_to(&self, settings: &mut StoredSettings) {
        if let Some(language) = self.language.clone() {
            settings.language = language;
        }
        if let Some(theme) = self.theme.clone() {
            settings.theme = theme;
        }
        if let Some(data_unit_system) = self.data_unit_system {
            settings.data_unit_system = data_unit_system;
        }
        if let Some(notifications) = self.notifications {
            settings.notifications = notifications;
        }
        if let Some(state_location) = self.state_location.clone() {
            settings.state_location = state_location;
        }
        if self.state_location_bookmark.is_some() {
            settings.state_location_bookmark =
                normalize_optional_string(self.state_location_bookmark.clone());
        }
        if let Some(max_log_lines) = self.max_log_lines {
            settings.max_log_lines = max_log_lines;
        }
        if let Some(close_action) = self.close_action.clone() {
            settings.close_action = close_action;
        }
        if let Some(mcp_enabled) = self.mcp_enabled {
            settings.mcp_enabled = mcp_enabled;
        }
        if let Some(update_channel) = self.update_channel {
            settings.update_channel = update_channel;
        }
    }
}

impl From<McpSettingsPatch> for SettingsPatch {
    fn from(value: McpSettingsPatch) -> Self {
        Self {
            language: value.language,
            theme: value.theme,
            data_unit_system: value.data_unit_system,
            notifications: value.notifications,
            state_location: None,
            state_location_bookmark: None,
            max_log_lines: None,
            close_action: value.close_action,
            mcp_enabled: value.mcp_enabled,
            update_channel: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SyncTaskRecord {
    pub id: String,
    pub name: String,
    pub source: String,
    #[serde(default)]
    pub source_bookmark: Option<String>,
    #[serde(default)]
    pub source_network_mount: Option<NetworkMountRecord>,
    pub target: String,
    #[serde(default)]
    pub target_bookmark: Option<String>,
    #[serde(default)]
    pub target_network_mount: Option<NetworkMountRecord>,
    #[serde(default)]
    pub checksum_mode: bool,
    #[serde(default = "default_verify_after_copy")]
    pub verify_after_copy: bool,
    #[serde(default)]
    pub exclusion_sets: Vec<String>,
    #[serde(default)]
    pub watch_mode: bool,
    #[serde(default)]
    pub auto_unmount: bool,
    #[serde(default)]
    pub source_type: Option<SourceType>,
    #[serde(default)]
    pub source_uuid: Option<String>,
    #[serde(default)]
    pub source_uuid_type: Option<SourceUuidType>,
    #[serde(default)]
    pub source_sub_path: Option<String>,
    #[serde(default)]
    pub source_identity: Option<SourceIdentitySnapshot>,
    #[serde(default)]
    pub recurring_schedules: Vec<RecurringScheduleRecord>,
    /// 저장 규칙 템플릿 ID. `None`이면 원본 폴더 구조를 그대로 미러링한다.
    #[serde(default)]
    pub save_rule_id: Option<String>,
    /// 같은 대상으로 함께 동기화할 추가 소스들 (ADR-0039).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_sources: Vec<ExtraSourceRecord>,
    /// 이미 복사한 사진·RAW·영상은 타깃에서 지워져도 다시 복사하지 않는다 (ADR-0040).
    #[serde(default)]
    pub skip_previously_copied: bool,
}

/// 추가 소스 하나 (ADR-0039). 기본 소스와 같은 필드를 쓰되 SMB 자동 마운트는 지원하지 않는다.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ExtraSourceRecord {
    pub source: String,
    #[serde(default)]
    pub source_bookmark: Option<String>,
    #[serde(default)]
    pub source_type: Option<SourceType>,
    #[serde(default)]
    pub source_uuid: Option<String>,
    #[serde(default)]
    pub source_uuid_type: Option<SourceUuidType>,
    #[serde(default)]
    pub source_sub_path: Option<String>,
    #[serde(default)]
    pub source_identity: Option<SourceIdentitySnapshot>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SourceIdentitySnapshot {
    #[serde(default)]
    pub device_serial: Option<String>,
    #[serde(default)]
    pub media_uuid: Option<String>,
    #[serde(default)]
    pub device_guid: Option<String>,
    #[serde(default)]
    pub transport_serial: Option<String>,
    #[serde(default)]
    pub bus_protocol: Option<String>,
    #[serde(default)]
    pub filesystem_name: Option<String>,
    #[serde(default)]
    pub total_bytes: Option<u64>,
    #[serde(default)]
    pub volume_name: Option<String>,
    #[serde(default)]
    pub last_seen_disk_uuid: Option<String>,
    #[serde(default)]
    pub last_seen_volume_uuid: Option<String>,
    #[serde(default)]
    pub sd_card_cid: Option<String>,
    /// DCIM 이미지 EXIF에서 마지막으로 본 카메라 바디 시리얼 (카드가 아닌 카메라 식별)
    #[serde(default)]
    pub camera_body_serial: Option<String>,
    /// PRIVATE/DCIM 카메라 폴더 구조 시그니처 (카메라 계열 식별)
    #[serde(default)]
    pub camera_folder_signature: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CreateSyncTaskRequest {
    pub name: String,
    pub source: String,
    #[serde(default)]
    pub source_bookmark: Option<String>,
    #[serde(default)]
    pub source_network_mount: Option<NetworkMountRecord>,
    pub target: String,
    #[serde(default)]
    pub target_bookmark: Option<String>,
    #[serde(default)]
    pub target_network_mount: Option<NetworkMountRecord>,
    #[serde(default)]
    pub checksum_mode: bool,
    #[serde(default = "default_verify_after_copy")]
    pub verify_after_copy: bool,
    #[serde(default)]
    pub exclusion_sets: Vec<String>,
    #[serde(default)]
    pub watch_mode: bool,
    #[serde(default)]
    pub auto_unmount: bool,
    #[serde(default)]
    pub source_type: Option<SourceType>,
    #[serde(default)]
    pub source_uuid: Option<String>,
    #[serde(default)]
    pub source_uuid_type: Option<SourceUuidType>,
    #[serde(default)]
    pub source_sub_path: Option<String>,
    #[serde(default)]
    pub source_identity: Option<SourceIdentitySnapshot>,
    #[serde(default)]
    pub recurring_schedules: Vec<RecurringScheduleRecord>,
    #[serde(default)]
    pub save_rule_id: Option<String>,
    #[serde(default)]
    pub extra_sources: Vec<ExtraSourceRecord>,
    #[serde(default)]
    pub skip_previously_copied: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, Default)]
#[serde(rename_all = "camelCase")]
pub struct UpdateSyncTaskRequest {
    pub task_id: String,
    pub name: Option<String>,
    pub source: Option<String>,
    pub source_bookmark: Option<String>,
    pub source_network_mount: Option<NetworkMountRecord>,
    pub target: Option<String>,
    pub target_bookmark: Option<String>,
    pub target_network_mount: Option<NetworkMountRecord>,
    pub checksum_mode: Option<bool>,
    pub verify_after_copy: Option<bool>,
    pub exclusion_sets: Option<Vec<String>>,
    pub watch_mode: Option<bool>,
    pub auto_unmount: Option<bool>,
    pub source_type: Option<SourceType>,
    pub source_uuid: Option<String>,
    pub source_uuid_type: Option<SourceUuidType>,
    pub source_sub_path: Option<String>,
    pub source_identity: Option<SourceIdentitySnapshot>,
    pub recurring_schedules: Option<Vec<RecurringScheduleRecord>>,
    /// `Some(Some(id))`로 설정, `Some(None)`으로 해제, `None`이면 유지.
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub save_rule_id: Option<Option<String>>,
    /// `Some`이면 추가 소스 목록 전체를 바꾼다.
    #[serde(default)]
    pub extra_sources: Option<Vec<ExtraSourceRecord>>,
    #[serde(default)]
    pub skip_previously_copied: Option<bool>,
}

/// JSON `null`을 `Some(None)`(해제)으로, 필드 생략을 `None`(유지)으로 구분한다.
pub(crate) fn deserialize_double_option<'de, D>(
    deserializer: D,
) -> Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<String>::deserialize(deserializer).map(Some)
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct NetworkMountRecord {
    pub scheme: NetworkMountScheme,
    pub remount_url: String,
    #[serde(default)]
    pub username: Option<String>,
    pub mount_root_path: String,
    pub relative_path_from_mount_root: String,
    #[serde(default = "default_network_mount_enabled")]
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum NetworkMountScheme {
    Smb,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ExclusionSetRecord {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub patterns: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConfigStoreChangedEvent {
    pub scopes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SettingsEnvelope {
    pub settings: SettingsSnapshot,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SyncTaskEnvelope {
    pub task: SyncTaskRecord,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SyncTasksEnvelope {
    pub tasks: Vec<SyncTaskRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ExclusionSetEnvelope {
    pub set: ExclusionSetRecord,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ExclusionSetsEnvelope {
    pub sets: Vec<ExclusionSetRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SaveRuleTemplateEnvelope {
    pub template: SaveRuleTemplateRecord,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SaveRuleTemplatesEnvelope {
    pub templates: Vec<SaveRuleTemplateRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DeleteResultEnvelope {
    pub deleted: bool,
}

pub type AppSettings = StoredSettings;
pub type ThemeSetting = ThemeMode;
pub type CloseActionSetting = CloseAction;
pub type UpdateSettingsPayload = SettingsPatch;
pub type NewSyncTaskRecord = CreateSyncTaskRequest;
pub type SyncTaskSourceType = SourceType;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE", tag = "type")]
pub enum ConfigStoreError {
    ParseError {
        message: String,
        file_path: String,
        raw_content: String,
        line: Option<usize>,
        column: Option<usize>,
    },
    IoError {
        message: String,
        file_path: Option<String>,
    },
    ValidationError {
        message: String,
    },
    NotFound {
        message: String,
    },
}

impl ConfigStoreError {
    pub fn message(&self) -> &str {
        match self {
            Self::ParseError { message, .. }
            | Self::IoError { message, .. }
            | Self::ValidationError { message }
            | Self::NotFound { message } => message,
        }
    }

    pub fn to_tauri_error_string(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| self.message().to_string())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppConfigSnapshot {
    pub settings: SettingsSnapshot,
    pub tasks: Vec<SyncTaskRecord>,
    pub exclusion_sets: Vec<ExclusionSetRecord>,
}

#[derive(Debug, Clone)]
pub struct ConfigStore {
    config_dir: PathBuf,
}

impl ConfigStore {
    pub fn from_app(app: &tauri::AppHandle) -> Result<Self, ConfigStoreError> {
        Ok(Self {
            config_dir: config_dir_for_app(app)?,
        })
    }

    pub fn from_config_dir(config_dir: PathBuf) -> Self {
        Self { config_dir }
    }

    pub fn config_dir(&self) -> &Path {
        &self.config_dir
    }

    pub fn settings_file_path(&self) -> PathBuf {
        self.config_dir.join(SETTINGS_FILE_NAME)
    }

    pub fn tasks_file_path(&self) -> PathBuf {
        self.config_dir.join(TASKS_FILE_NAME)
    }

    pub fn exclusion_sets_file_path(&self) -> PathBuf {
        self.config_dir.join(EXCLUSION_SETS_FILE_NAME)
    }

    pub fn save_rule_templates_file_path(&self) -> PathBuf {
        self.config_dir.join(SAVE_RULE_TEMPLATES_FILE_NAME)
    }

    /// 저장 규칙 템플릿을 읽는다. 파일이 없으면 기본 템플릿으로 만들고,
    /// 사용자가 지운 기본 템플릿은 되살리지 않는다 (초기화 명령으로만 복원).
    pub fn load_save_rule_templates(
        &self,
    ) -> Result<Vec<SaveRuleTemplateRecord>, ConfigStoreError> {
        self.ensure_config_dir()?;
        let path = self.save_rule_templates_file_path();
        let stored: Vec<SaveRuleTemplateRecord> =
            self.load_or_create_yaml(&path, save_rules::built_in_templates())?;
        let normalized = normalize_save_rule_templates(stored);
        self.write_if_changed(&path, &normalized)?;
        Ok(normalized)
    }

    pub fn save_save_rule_templates(
        &self,
        templates: &[SaveRuleTemplateRecord],
    ) -> Result<(), ConfigStoreError> {
        self.ensure_config_dir()?;
        self.write_yaml_atomic(&self.save_rule_templates_file_path(), templates)
    }

    pub fn load_settings(&self) -> Result<StoredSettings, ConfigStoreError> {
        self.ensure_config_dir()?;
        let path = self.settings_file_path();
        let settings = self.load_or_create_yaml(&path, default_settings())?;
        let normalized = normalize_loaded_settings(settings)?;
        self.write_if_changed(&path, &normalized)?;
        Ok(normalized)
    }

    pub fn save_settings(&self, settings: &StoredSettings) -> Result<(), ConfigStoreError> {
        self.ensure_config_dir()?;
        self.write_yaml_atomic(&self.settings_file_path(), settings)
    }

    pub fn reset_settings(&self) -> Result<StoredSettings, ConfigStoreError> {
        let settings = default_settings();
        self.save_settings(&settings)?;
        Ok(settings)
    }

    pub fn regenerate_mcp_auth_token(&self) -> Result<StoredSettings, ConfigStoreError> {
        let mut settings = self.load_settings()?;
        settings.mcp_auth_token = Some(generate_mcp_auth_token()?);
        self.save_settings(&settings)?;
        Ok(settings)
    }

    pub fn load_tasks(&self) -> Result<Vec<SyncTaskRecord>, ConfigStoreError> {
        self.ensure_config_dir()?;
        let path = self.tasks_file_path();
        let stored: Vec<SyncTaskRecord> =
            self.load_or_create_yaml(&path, Vec::<SyncTaskRecord>::new())?;
        let normalized = normalize_task_records(stored)?;
        self.write_if_changed(&path, &normalized)?;
        Ok(normalized)
    }

    /// 작업 목록을 읽기만 한다. `load_tasks`와 달리 정규화 결과를 다시 쓰거나 파일을 만들지
    /// 않으므로, 다른 곳에서 동시에 저장한 편집·삭제를 되돌리지 않는다.
    pub fn read_tasks(&self) -> Result<Vec<SyncTaskRecord>, ConfigStoreError> {
        let path = self.tasks_file_path();
        let raw = match fs::read_to_string(&path) {
            Ok(raw) => raw,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => {
                return Err(ConfigStoreError::IoError {
                    message: format!("Failed to read config file: {error}"),
                    file_path: Some(path.to_string_lossy().to_string()),
                })
            }
        };
        if raw.trim().is_empty() {
            return Ok(Vec::new());
        }
        let stored: Vec<SyncTaskRecord> =
            serde_yaml::from_str(&raw).map_err(|error| parse_error(&path, raw, error))?;
        normalize_task_records(stored)
    }

    pub fn save_tasks(&self, tasks: &[SyncTaskRecord]) -> Result<(), ConfigStoreError> {
        self.ensure_config_dir()?;
        self.write_yaml_atomic(&self.tasks_file_path(), tasks)
    }

    pub fn load_exclusion_sets(&self) -> Result<Vec<ExclusionSetRecord>, ConfigStoreError> {
        self.ensure_config_dir()?;
        let path = self.exclusion_sets_file_path();
        let stored: Vec<ExclusionSetRecord> =
            self.load_or_create_yaml(&path, default_exclusion_sets())?;
        let normalized = normalize_exclusion_sets(stored);
        self.write_if_changed(&path, &normalized)?;
        Ok(normalized)
    }

    pub fn save_exclusion_sets(&self, sets: &[ExclusionSetRecord]) -> Result<(), ConfigStoreError> {
        self.ensure_config_dir()?;
        self.write_yaml_atomic(&self.exclusion_sets_file_path(), sets)
    }

    pub fn write_raw_file_at_path(
        &self,
        path: &Path,
        content: impl AsRef<[u8]>,
    ) -> Result<(), ConfigStoreError> {
        self.ensure_config_dir()?;
        self.write_yaml_atomic_bytes(path, content.as_ref())
    }

    pub async fn load_snapshot(
        &self,
        app: &tauri::AppHandle,
    ) -> Result<AppConfigSnapshot, ConfigStoreError> {
        let settings = self.load_settings()?;
        let tasks = self.load_tasks()?;
        let exclusion_sets = self.load_exclusion_sets()?;
        let settings = settings_snapshot_from_store(app, settings).await?;
        Ok(AppConfigSnapshot {
            settings,
            tasks,
            exclusion_sets,
        })
    }

    fn ensure_config_dir(&self) -> Result<(), ConfigStoreError> {
        fs::create_dir_all(&self.config_dir).map_err(|error| ConfigStoreError::IoError {
            message: format!("Failed to create config dir: {error}"),
            file_path: Some(self.config_dir.to_string_lossy().to_string()),
        })
    }

    fn load_or_create_yaml<T>(&self, path: &Path, default_value: T) -> Result<T, ConfigStoreError>
    where
        T: Clone + Serialize + for<'de> Deserialize<'de>,
    {
        match fs::read_to_string(path) {
            Ok(raw) => {
                if raw.trim().is_empty() {
                    self.write_yaml_atomic(path, &default_value)?;
                    return Ok(default_value);
                }
                serde_yaml::from_str::<T>(&raw).map_err(|error| parse_error(path, raw, error))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                self.write_yaml_atomic(path, &default_value)?;
                Ok(default_value)
            }
            Err(error) => Err(ConfigStoreError::IoError {
                message: format!("Failed to read config file: {error}"),
                file_path: Some(path.to_string_lossy().to_string()),
            }),
        }
    }

    fn write_if_changed<T>(&self, path: &Path, value: &T) -> Result<(), ConfigStoreError>
    where
        T: Serialize,
    {
        let next =
            serde_yaml::to_string(value).map_err(|error| ConfigStoreError::ValidationError {
                message: format!("Failed to serialize config: {error}"),
            })?;
        match fs::read_to_string(path) {
            Ok(current) if current == next => Ok(()),
            Ok(_) | Err(_) => self.write_yaml_atomic_bytes(path, next.as_bytes()),
        }
    }

    fn write_yaml_atomic<T>(&self, path: &Path, value: &T) -> Result<(), ConfigStoreError>
    where
        T: Serialize + ?Sized,
    {
        let yaml =
            serde_yaml::to_string(value).map_err(|error| ConfigStoreError::ValidationError {
                message: format!("Failed to serialize config: {error}"),
            })?;
        self.write_yaml_atomic_bytes(path, yaml.as_bytes())
    }

    fn write_yaml_atomic_bytes(&self, path: &Path, bytes: &[u8]) -> Result<(), ConfigStoreError> {
        let Some(parent) = path.parent() else {
            return Err(ConfigStoreError::IoError {
                message: "Config file path has no parent".to_string(),
                file_path: Some(path.to_string_lossy().to_string()),
            });
        };

        fs::create_dir_all(parent).map_err(|error| ConfigStoreError::IoError {
            message: format!("Failed to prepare config dir: {error}"),
            file_path: Some(parent.to_string_lossy().to_string()),
        })?;

        let mut temp =
            NamedTempFile::new_in(parent).map_err(|error| ConfigStoreError::IoError {
                message: format!("Failed to create temp config file: {error}"),
                file_path: Some(path.to_string_lossy().to_string()),
            })?;
        std::io::Write::write_all(&mut temp, bytes).map_err(|error| ConfigStoreError::IoError {
            message: format!("Failed to write temp config file: {error}"),
            file_path: Some(path.to_string_lossy().to_string()),
        })?;
        temp.flush().map_err(|error| ConfigStoreError::IoError {
            message: format!("Failed to flush temp config file: {error}"),
            file_path: Some(path.to_string_lossy().to_string()),
        })?;
        temp.persist(path)
            .map_err(|error| ConfigStoreError::IoError {
                message: format!("Failed to persist config file: {}", error.error),
                file_path: Some(path.to_string_lossy().to_string()),
            })?;
        Ok(())
    }
}

pub(crate) fn normalize_network_mount_relative_subpath(
    value: &str,
) -> Result<String, ConfigStoreError> {
    let trimmed = value.trim().trim_start_matches('/');
    if trimmed.is_empty() {
        return Ok(".".to_string());
    }

    let mut parts = Vec::new();
    for component in Path::new(trimmed).components() {
        match component {
            Component::Normal(part) => parts.push(part.to_os_string()),
            Component::CurDir => {}
            Component::ParentDir => {
                return Err(ConfigStoreError::ValidationError {
                    message:
                        "Network mount relative path cannot contain parent-directory components"
                            .to_string(),
                });
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(ConfigStoreError::ValidationError {
                    message: "Network mount relative path must stay below the mount root"
                        .to_string(),
                });
            }
        }
    }

    if parts.is_empty() {
        return Ok(".".to_string());
    }

    Ok(parts
        .iter()
        .collect::<PathBuf>()
        .to_string_lossy()
        .to_string())
}

pub fn app_support_dir_for_app<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> Result<PathBuf, ConfigStoreError> {
    if let Some(override_dir) = override_app_support_dir() {
        return Ok(override_dir);
    }

    app.path()
        .app_data_dir()
        .map_err(|error| ConfigStoreError::IoError {
            message: format!("Failed to resolve app data dir: {error}"),
            file_path: None,
        })
}

pub fn default_app_support_dir() -> Result<PathBuf, ConfigStoreError> {
    app_support_dir_for_identifier(&distribution::configured_app_identifier())
}

pub fn app_support_dir_for_identifier(identifier: &str) -> Result<PathBuf, ConfigStoreError> {
    if let Some(override_dir) = override_app_support_dir() {
        return Ok(override_dir);
    }

    let home = env::var("HOME").map_err(|error| ConfigStoreError::IoError {
        message: format!("HOME is not set: {error}"),
        file_path: None,
    })?;

    Ok(PathBuf::from(home)
        .join("Library")
        .join("Application Support")
        .join(identifier))
}

pub fn config_dir_for_app(app: &tauri::AppHandle) -> Result<PathBuf, ConfigStoreError> {
    Ok(app_support_dir_for_app(app)?.join("config"))
}

pub fn default_config_dir() -> Result<PathBuf, ConfigStoreError> {
    Ok(default_app_support_dir()?.join("config"))
}

pub fn config_dir_for_identifier(identifier: &str) -> Result<PathBuf, ConfigStoreError> {
    Ok(app_support_dir_for_identifier(identifier)?.join("config"))
}

pub fn control_plane_socket_path_for_app(
    app: &tauri::AppHandle,
) -> Result<PathBuf, ConfigStoreError> {
    Ok(app_support_dir_for_app(app)?
        .join("control")
        .join(CONTROL_PLANE_SOCKET_FILE_NAME))
}

pub fn default_control_plane_socket_path() -> Result<PathBuf, ConfigStoreError> {
    Ok(default_app_support_dir()?
        .join("control")
        .join(CONTROL_PLANE_SOCKET_FILE_NAME))
}

pub async fn settings_snapshot_from_store(
    app: &tauri::AppHandle,
    settings: StoredSettings,
) -> Result<SettingsSnapshot, ConfigStoreError> {
    let supporter_status = supporter::get_supporter_status_for_app(app.clone())
        .await
        .map_err(|message| ConfigStoreError::IoError {
            message,
            file_path: None,
        })?;
    Ok(SettingsSnapshot {
        language: settings.language,
        theme: settings.theme,
        data_unit_system: settings.data_unit_system,
        notifications: settings.notifications,
        state_location: settings.state_location,
        state_location_bookmark: settings.state_location_bookmark,
        max_log_lines: settings.max_log_lines,
        close_action: settings.close_action,
        is_registered: supporter_status.is_registered,
        launch_at_login: launch_at_login_status_or_default(
            app.autolaunch()
                .is_enabled()
                .map_err(|error| error.to_string()),
        ),
        mcp_enabled: settings.mcp_enabled,
        update_channel: settings.update_channel,
    })
}

pub(crate) fn launch_at_login_status_or_default(result: Result<bool, String>) -> bool {
    match result {
        Ok(enabled) => enabled,
        Err(error) => {
            eprintln!("[Autostart] Failed to read launch-at-login status: {error}");
            false
        }
    }
}

pub fn apply_settings_patch(mut settings: StoredSettings, patch: SettingsPatch) -> StoredSettings {
    if let Some(language) = patch.language {
        settings.language = language;
    }
    if let Some(theme) = patch.theme {
        settings.theme = theme;
    }
    if let Some(data_unit_system) = patch.data_unit_system {
        settings.data_unit_system = data_unit_system;
    }
    if let Some(notifications) = patch.notifications {
        settings.notifications = notifications;
    }
    if let Some(state_location) = patch.state_location {
        settings.state_location = state_location;
    }
    if patch.state_location_bookmark.is_some() {
        settings.state_location_bookmark = normalize_optional_string(patch.state_location_bookmark);
    }
    if let Some(max_log_lines) = patch.max_log_lines {
        settings.max_log_lines = max_log_lines;
    }
    if let Some(close_action) = patch.close_action {
        settings.close_action = close_action;
    }
    if let Some(mcp_enabled) = patch.mcp_enabled {
        settings.mcp_enabled = mcp_enabled;
    }
    if let Some(update_channel) = patch.update_channel {
        settings.update_channel = update_channel;
    }
    settings
}

pub fn normalize_sync_task(task: SyncTaskRecord) -> Result<SyncTaskRecord, ConfigStoreError> {
    if task.name.trim().is_empty() {
        return Err(ConfigStoreError::ValidationError {
            message: "Task name cannot be empty".to_string(),
        });
    }
    if task.target.trim().is_empty() {
        return Err(ConfigStoreError::ValidationError {
            message: "Task target cannot be empty".to_string(),
        });
    }

    let mut normalized = task;
    let normalized_source = normalize_task_source(&normalized);
    if normalized_source.trim().is_empty() {
        return Err(ConfigStoreError::ValidationError {
            message: "Task source cannot be empty".to_string(),
        });
    }
    normalized.source = normalized_source;
    normalized.source_network_mount = normalize_network_mount(normalized.source_network_mount)?;
    normalized.target_network_mount = normalize_network_mount(normalized.target_network_mount)?;

    if normalized.source_type != Some(SourceType::Uuid) {
        normalized.source_type = Some(SourceType::Path);
        normalized.source_uuid = None;
        normalized.source_uuid_type = None;
        normalized.source_sub_path = None;
        normalized.source_identity = None;
    } else {
        let sub_path = normalized
            .source_sub_path
            .clone()
            .unwrap_or_else(|| "/".to_string());
        normalized.source_sub_path = Some(normalize_uuid_sub_path(&sub_path));
    }

    normalized.recurring_schedules = normalize_recurring_schedules(normalized.recurring_schedules)
        .map_err(|message| ConfigStoreError::ValidationError { message })?;

    normalized
        .exclusion_sets
        .retain(|value| !value.trim().is_empty());
    normalized.save_rule_id =
        normalize_optional_string(normalized.save_rule_id).map(|value| value.trim().to_string());
    normalized.extra_sources = normalized
        .extra_sources
        .into_iter()
        .map(normalize_extra_source)
        .collect::<Result<_, _>>()?;
    normalized.auto_unmount = should_enable_auto_unmount(&normalized);

    Ok(normalized)
}

pub fn build_sync_task_record(
    id: String,
    request: CreateSyncTaskRequest,
) -> Result<SyncTaskRecord, ConfigStoreError> {
    let task = normalize_sync_task(SyncTaskRecord {
        id,
        name: request.name,
        source: request.source,
        source_bookmark: normalize_optional_string(request.source_bookmark),
        source_network_mount: normalize_network_mount(request.source_network_mount)?,
        target: request.target,
        target_bookmark: normalize_optional_string(request.target_bookmark),
        target_network_mount: normalize_network_mount(request.target_network_mount)?,
        checksum_mode: request.checksum_mode,
        verify_after_copy: request.verify_after_copy,
        exclusion_sets: request.exclusion_sets,
        watch_mode: request.watch_mode,
        auto_unmount: request.auto_unmount,
        source_type: request.source_type,
        source_uuid: request.source_uuid,
        source_uuid_type: request.source_uuid_type,
        source_sub_path: request.source_sub_path,
        source_identity: request.source_identity,
        recurring_schedules: request.recurring_schedules,
        save_rule_id: request.save_rule_id,
        extra_sources: request.extra_sources,
        skip_previously_copied: request.skip_previously_copied,
    })?;

    validate_strict_recurring_schedule_ids(&task.recurring_schedules)
        .map_err(|message| ConfigStoreError::ValidationError { message })?;
    validate_guided_preset_compatible_schedules(&task.recurring_schedules)
        .map_err(|message| ConfigStoreError::ValidationError { message })?;

    Ok(task)
}

pub fn apply_sync_task_update(
    task: SyncTaskRecord,
    update: &UpdateSyncTaskRequest,
) -> Result<SyncTaskRecord, ConfigStoreError> {
    let source_changed = update
        .source
        .as_ref()
        .is_some_and(|value| value != &task.source)
        || update.source_bookmark.as_ref().is_some_and(|value| {
            normalize_optional_string(Some(value.clone())) != task.source_bookmark
        })
        || update
            .source_type
            .as_ref()
            .is_some_and(|value| Some(value.clone()) != task.source_type)
        || update
            .source_uuid
            .as_ref()
            .is_some_and(|value| Some(value.clone()) != task.source_uuid)
        || update
            .source_uuid_type
            .as_ref()
            .is_some_and(|value| Some(value.clone()) != task.source_uuid_type)
        || update
            .source_sub_path
            .as_ref()
            .is_some_and(|value| Some(value.clone()) != task.source_sub_path);
    let target_changed = update
        .target
        .as_ref()
        .is_some_and(|value| value != &task.target)
        || update.target_bookmark.as_ref().is_some_and(|value| {
            normalize_optional_string(Some(value.clone())) != task.target_bookmark
        });
    let next_source_bookmark = if update.source_bookmark.is_some() {
        normalize_optional_string(update.source_bookmark.clone())
    } else {
        task.source_bookmark.clone()
    };
    let next_target_bookmark = if update.target_bookmark.is_some() {
        normalize_optional_string(update.target_bookmark.clone())
    } else {
        task.target_bookmark.clone()
    };
    let next_source_network_mount = if update.source_network_mount.is_some() || source_changed {
        normalize_network_mount(update.source_network_mount.clone())?
    } else {
        task.source_network_mount.clone()
    };
    let next_target_network_mount = if update.target_network_mount.is_some() || target_changed {
        normalize_network_mount(update.target_network_mount.clone())?
    } else {
        task.target_network_mount.clone()
    };
    let mut next = SyncTaskRecord {
        id: task.id,
        name: update.name.clone().unwrap_or(task.name),
        source: update.source.clone().unwrap_or(task.source),
        source_bookmark: next_source_bookmark,
        source_network_mount: next_source_network_mount,
        target: update.target.clone().unwrap_or(task.target),
        target_bookmark: next_target_bookmark,
        target_network_mount: next_target_network_mount,
        checksum_mode: update.checksum_mode.unwrap_or(task.checksum_mode),
        verify_after_copy: update.verify_after_copy.unwrap_or(task.verify_after_copy),
        exclusion_sets: update.exclusion_sets.clone().unwrap_or(task.exclusion_sets),
        watch_mode: update.watch_mode.unwrap_or(task.watch_mode),
        auto_unmount: update.auto_unmount.unwrap_or(task.auto_unmount),
        source_type: update.source_type.clone().or(task.source_type),
        source_uuid: update.source_uuid.clone().or(task.source_uuid),
        source_uuid_type: update.source_uuid_type.clone().or(task.source_uuid_type),
        source_sub_path: update.source_sub_path.clone().or(task.source_sub_path),
        source_identity: update.source_identity.clone().or(task.source_identity),
        recurring_schedules: update
            .recurring_schedules
            .clone()
            .unwrap_or(task.recurring_schedules),
        save_rule_id: match &update.save_rule_id {
            Some(value) => value.clone(),
            None => task.save_rule_id,
        },
        extra_sources: update.extra_sources.clone().unwrap_or(task.extra_sources),
        skip_previously_copied: update
            .skip_previously_copied
            .unwrap_or(task.skip_previously_copied),
    };
    if update.source_identity.is_none() && source_changed {
        next.source_identity = None;
    }
    let next = normalize_sync_task(next)?;

    if update.recurring_schedules.is_some() {
        validate_strict_recurring_schedule_ids(&next.recurring_schedules)
            .map_err(|message| ConfigStoreError::ValidationError { message })?;
        validate_guided_preset_compatible_schedules(&next.recurring_schedules)
            .map_err(|message| ConfigStoreError::ValidationError { message })?;
    }

    Ok(next)
}

pub fn validate_exclusion_sets(sets: &[ExclusionSetRecord]) -> Result<(), ConfigStoreError> {
    for set in sets {
        input_validation::validate_exclude_patterns(&set.patterns).map_err(|error| {
            ConfigStoreError::ValidationError {
                message: format!("Invalid exclusion set '{}': {error}", set.name),
            }
        })?;
    }
    Ok(())
}

pub fn validate_save_rule_templates(
    templates: &[SaveRuleTemplateRecord],
) -> Result<(), ConfigStoreError> {
    let mut seen = std::collections::HashSet::new();
    for template in templates {
        input_validation::validate_task_id(&template.id).map_err(|error| {
            ConfigStoreError::ValidationError {
                message: format!("Invalid save rule template id '{}': {error}", template.id),
            }
        })?;
        if !seen.insert(template.id.as_str()) {
            return Err(ConfigStoreError::ValidationError {
                message: format!("Duplicate save rule template id '{}'", template.id),
            });
        }
        save_rules::validate_template(template).map_err(|error| {
            ConfigStoreError::ValidationError {
                message: format!("Invalid save rule template '{}': {error}", template.name),
            }
        })?;
    }
    Ok(())
}

/// 기본 제공 템플릿의 `builtIn` 플래그를 ID 기준으로 바로잡고, 각 템플릿을 정규화한다.
pub fn normalize_save_rule_templates(
    templates: Vec<SaveRuleTemplateRecord>,
) -> Vec<SaveRuleTemplateRecord> {
    let built_in_ids: std::collections::HashSet<String> = save_rules::built_in_templates()
        .into_iter()
        .map(|template| template.id)
        .collect();
    let mut seen = std::collections::HashSet::new();
    templates
        .into_iter()
        .filter(|template| seen.insert(template.id.clone()))
        .map(|mut template| {
            template.built_in = built_in_ids.contains(&template.id);
            save_rules::normalize_template(template)
        })
        .collect()
}

fn parse_error(path: &Path, raw_content: String, error: serde_yaml::Error) -> ConfigStoreError {
    let line = error.location().map(|location| location.line());
    let column = error.location().map(|location| location.column());
    ConfigStoreError::ParseError {
        message: error.to_string(),
        file_path: path.to_string_lossy().to_string(),
        raw_content,
        line,
        column,
    }
}

fn override_app_support_dir() -> Option<PathBuf> {
    env::var(APP_SUPPORT_DIR_OVERRIDE_ENV)
        .ok()
        .filter(|value| !value.trim().is_empty())
        .map(PathBuf::from)
}

fn default_language() -> String {
    "en".to_string()
}

fn normalize_optional_string(value: Option<String>) -> Option<String> {
    value.and_then(|value| {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(value)
        }
    })
}

fn normalize_trimmed_optional_string(value: Option<String>) -> Option<String> {
    value.and_then(|value| {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    })
}

fn normalize_mcp_auth_token(value: Option<String>) -> Option<String> {
    value.and_then(|value| {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    })
}

fn generate_mcp_auth_token() -> Result<String, ConfigStoreError> {
    let mut bytes = [0u8; 32];
    let mut file = fs::File::open("/dev/urandom").map_err(|error| ConfigStoreError::IoError {
        message: format!("Failed to open /dev/urandom for MCP auth token: {error}"),
        file_path: Some("/dev/urandom".to_string()),
    })?;
    file.read_exact(&mut bytes)
        .map_err(|error| ConfigStoreError::IoError {
            message: format!("Failed to read MCP auth token entropy: {error}"),
            file_path: Some("/dev/urandom".to_string()),
        })?;

    let mut token = String::from("swmcp_");
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut token, "{byte:02x}");
    }
    Ok(token)
}

fn normalize_loaded_settings(
    mut settings: StoredSettings,
) -> Result<StoredSettings, ConfigStoreError> {
    settings.state_location_bookmark = normalize_optional_string(settings.state_location_bookmark);
    settings.mcp_auth_token = match normalize_mcp_auth_token(settings.mcp_auth_token) {
        Some(token) => Some(token),
        None => Some(generate_mcp_auth_token()?),
    };
    Ok(settings)
}

fn sanitize_network_mount_locator(
    remount_url: &str,
    username: Option<String>,
) -> Result<(String, Option<String>), ConfigStoreError> {
    let mut url = Url::parse(remount_url).map_err(|error| ConfigStoreError::ValidationError {
        message: format!("Network mount remount URL is invalid: {error}"),
    })?;
    if url.scheme() != "smb" {
        return Err(ConfigStoreError::ValidationError {
            message: "Network mount remount URL must use smb://".to_string(),
        });
    }

    let extracted_username = {
        let user = url.username().trim();
        if user.is_empty() {
            None
        } else {
            Some(user.to_string())
        }
    };

    url.set_username("")
        .map_err(|_| ConfigStoreError::ValidationError {
            message: "Network mount remount URL username could not be sanitized".to_string(),
        })?;
    url.set_password(None)
        .map_err(|_| ConfigStoreError::ValidationError {
            message: "Network mount remount URL password could not be sanitized".to_string(),
        })?;

    Ok((url.to_string(), username.or(extracted_username)))
}

pub(crate) fn normalize_network_mount(
    value: Option<NetworkMountRecord>,
) -> Result<Option<NetworkMountRecord>, ConfigStoreError> {
    let Some(mut mount) = value else {
        return Ok(None);
    };

    mount.remount_url = mount.remount_url.trim().to_string();
    mount.mount_root_path = mount.mount_root_path.trim().to_string();
    mount.relative_path_from_mount_root =
        normalize_network_mount_relative_subpath(&mount.relative_path_from_mount_root)?;
    mount.username = normalize_trimmed_optional_string(mount.username);

    if mount.remount_url.is_empty() {
        return Err(ConfigStoreError::ValidationError {
            message: "Network mount remount URL cannot be empty".to_string(),
        });
    }

    if mount.mount_root_path.is_empty() {
        return Err(ConfigStoreError::ValidationError {
            message: "Network mount root path cannot be empty".to_string(),
        });
    }

    let (remount_url, username) =
        sanitize_network_mount_locator(&mount.remount_url, mount.username)?;
    mount.remount_url = remount_url;
    mount.username = username;

    Ok(Some(mount))
}

fn default_notifications() -> bool {
    true
}

fn default_verify_after_copy() -> bool {
    true
}

fn default_network_mount_enabled() -> bool {
    true
}

fn default_max_log_lines() -> u32 {
    DEFAULT_MAX_LOG_LINES
}

fn default_data_unit_system() -> DataUnitSystem {
    DataUnitSystem::Binary
}

fn default_settings() -> StoredSettings {
    StoredSettings {
        language: default_language(),
        theme: ThemeMode::System,
        data_unit_system: DataUnitSystem::Binary,
        notifications: true,
        state_location: String::new(),
        state_location_bookmark: None,
        max_log_lines: DEFAULT_MAX_LOG_LINES,
        close_action: CloseAction::Quit,
        mcp_enabled: false,
        mcp_auth_token: None,
        update_channel: UpdateChannel::Stable,
    }
}

pub fn default_settings_record() -> StoredSettings {
    default_settings()
}

fn default_exclusion_sets() -> Vec<ExclusionSetRecord> {
    vec![
        default_system_exclusion_set(),
        default_git_exclusion_set(),
        default_program_exclusion_set(),
    ]
}

pub fn default_exclusion_set_records() -> Vec<ExclusionSetRecord> {
    default_exclusion_sets()
}

fn default_system_exclusion_set() -> ExclusionSetRecord {
    ExclusionSetRecord {
        id: SYSTEM_DEFAULTS_SET_ID.to_string(),
        name: "System Junk".to_string(),
        patterns: vec![
            ".DS_Store",
            "._*",
            "Thumbs.db",
            ".Trash",
            "Desktop.ini",
            ".fseventsd",
            ".Spotlight-V100",
            ".Trashes",
            ".TemporaryItems",
        ]
        .into_iter()
        .map(str::to_string)
        .collect(),
    }
}

fn default_git_exclusion_set() -> ExclusionSetRecord {
    ExclusionSetRecord {
        id: GIT_SET_ID.to_string(),
        name: "Git".to_string(),
        patterns: vec![".git"].into_iter().map(str::to_string).collect(),
    }
}

fn legacy_program_exclusion_sets() -> Vec<ExclusionSetRecord> {
    vec![
        ExclusionSetRecord {
            id: "nodejs".to_string(),
            name: "Node.js".to_string(),
            patterns: vec![
                "node_modules",
                ".pnpm",
                ".pnpm-store",
                ".npm",
                ".yarn/cache",
                ".yarn/unplugged",
                ".pnp",
                ".pnp.js",
                "jspm_packages",
                "web_modules",
                ".next",
                "out",
                ".nuxt",
                ".output",
                ".svelte-kit",
                ".angular",
                ".vite",
                ".parcel-cache",
                ".cache",
                ".docusaurus",
                ".turbo",
                ".nx",
                ".temp",
                ".tmp",
                "dist",
                "build",
                "coverage",
                ".serverless",
                ".firebase",
                ".vercel",
            ]
            .into_iter()
            .map(str::to_string)
            .collect(),
        },
        ExclusionSetRecord {
            id: "python".to_string(),
            name: "Python".to_string(),
            patterns: vec![
                "__pycache__",
                "*.pyc",
                ".venv",
                "venv",
                "env",
                "ENV",
                ".tox",
                ".nox",
                ".pytest_cache",
                ".mypy_cache",
                ".ruff_cache",
                ".hypothesis",
                ".pyre",
                ".pytype",
                "__pypackages__",
                ".pdm-build",
                ".pdm-python",
                ".pixi",
                ".ipynb_checkpoints",
                "htmlcov",
                ".eggs",
                "*.egg-info",
                "build",
                "dist",
                ".pybuilder",
                "cython_debug",
                "instance",
                ".scrapy",
            ]
            .into_iter()
            .map(str::to_string)
            .collect(),
        },
        ExclusionSetRecord {
            id: "rust".to_string(),
            name: "Rust (Tauri)".to_string(),
            patterns: vec![
                "src-tauri/target",
                "**/src-tauri/target",
                "target",
                "debug",
                "Cargo.lock",
                "**/*.rs.bk",
                "**/mutants.out*",
            ]
            .into_iter()
            .map(str::to_string)
            .collect(),
        },
        ExclusionSetRecord {
            id: "jvm-build".to_string(),
            name: "JVM (Java/Kotlin/Gradle)".to_string(),
            patterns: vec![
                ".gradle",
                ".kotlin",
                "build",
                "out",
                "target",
                ".gradletasknamecache",
                ".mtj.tmp",
            ]
            .into_iter()
            .map(str::to_string)
            .collect(),
        },
        ExclusionSetRecord {
            id: "dotnet".to_string(),
            name: ".NET".to_string(),
            patterns: vec![
                "bin",
                "obj",
                "Debug",
                "Release",
                "artifacts",
                "TestResults",
                "CodeCoverage",
                "Logs",
            ]
            .into_iter()
            .map(str::to_string)
            .collect(),
        },
        ExclusionSetRecord {
            id: "ruby-rails".to_string(),
            name: "Ruby/Rails".to_string(),
            patterns: vec![
                ".bundle",
                "vendor/bundle",
                "tmp",
                "log",
                "coverage",
                ".yardoc",
                "_yardoc",
                "public/packs",
                "public/packs-test",
                "public/assets",
            ]
            .into_iter()
            .map(str::to_string)
            .collect(),
        },
        ExclusionSetRecord {
            id: "php-laravel".to_string(),
            name: "PHP/Laravel".to_string(),
            patterns: vec![
                "vendor",
                "bootstrap/cache",
                "storage",
                "public/storage",
                "public/build",
                "public/hot",
                ".vagrant",
            ]
            .into_iter()
            .map(str::to_string)
            .collect(),
        },
        ExclusionSetRecord {
            id: "dart-flutter".to_string(),
            name: "Dart/Flutter".to_string(),
            patterns: vec![
                ".dart_tool",
                ".pub",
                ".pub-preload-cache",
                ".flutter-plugins",
                ".flutter-plugins-dependencies",
                ".packages",
                ".packages.generated",
                "build",
                "coverage",
                "**/Flutter/ephemeral",
            ]
            .into_iter()
            .map(str::to_string)
            .collect(),
        },
        ExclusionSetRecord {
            id: "swift-xcode".to_string(),
            name: "Swift/Xcode".to_string(),
            patterns: vec![
                "DerivedData",
                ".build",
                "Carthage/Build",
                "Pods",
                "xcuserdata",
            ]
            .into_iter()
            .map(str::to_string)
            .collect(),
        },
        ExclusionSetRecord {
            id: "infra-terraform".to_string(),
            name: "Terraform".to_string(),
            patterns: vec![".terraform", ".terragrunt-cache"]
                .into_iter()
                .map(str::to_string)
                .collect(),
        },
    ]
}

fn default_program_exclusion_set() -> ExclusionSetRecord {
    let mut patterns = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for set in legacy_program_exclusion_sets() {
        extend_unique_patterns(&mut patterns, &mut seen, set.patterns);
    }
    ExclusionSetRecord {
        id: PROGRAM_SET_ID.to_string(),
        name: "Program".to_string(),
        patterns,
    }
}

fn is_legacy_program_set_id(id: &str) -> bool {
    LEGACY_PROGRAM_SET_IDS.contains(&id)
}

fn extend_unique_patterns(
    target: &mut Vec<String>,
    seen: &mut std::collections::HashSet<String>,
    patterns: Vec<String>,
) {
    for pattern in patterns {
        if seen.insert(pattern.clone()) {
            target.push(pattern);
        }
    }
}

fn extend_unique_program_patterns(
    target: &mut Vec<String>,
    seen: &mut std::collections::HashSet<String>,
    patterns: Vec<String>,
) {
    extend_unique_patterns(
        target,
        seen,
        patterns
            .into_iter()
            .filter(|pattern| !RETIRED_PROGRAM_DEFAULT_PATTERNS.contains(&pattern.as_str()))
            .collect(),
    );
}

fn normalize_git_patterns(patterns: Vec<String>) -> Vec<String> {
    let mut normalized = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for pattern in std::iter::once(".git".to_string()).chain(
        patterns
            .into_iter()
            .filter(|pattern| pattern != ".gitignore"),
    ) {
        if seen.insert(pattern.clone()) {
            normalized.push(pattern);
        }
    }
    normalized
}

fn normalize_exclusion_sets(sets: Vec<ExclusionSetRecord>) -> Vec<ExclusionSetRecord> {
    let mut system_patterns = None;
    let mut git_patterns = None;
    let mut program_patterns = default_program_exclusion_set().patterns;
    let mut seen_program_patterns: std::collections::HashSet<String> =
        program_patterns.iter().cloned().collect();
    let mut custom_sets = Vec::new();

    for set in sets {
        match set.id.as_str() {
            SYSTEM_DEFAULTS_SET_ID => {
                if system_patterns.is_none() {
                    system_patterns = Some(set.patterns);
                }
            }
            GIT_SET_ID => {
                git_patterns = Some(normalize_git_patterns(set.patterns));
            }
            PROGRAM_SET_ID => {
                extend_unique_program_patterns(
                    &mut program_patterns,
                    &mut seen_program_patterns,
                    set.patterns,
                );
            }
            id if is_legacy_program_set_id(id) => {
                extend_unique_program_patterns(
                    &mut program_patterns,
                    &mut seen_program_patterns,
                    set.patterns,
                );
            }
            _ => custom_sets.push(set),
        }
    }

    let system = ExclusionSetRecord {
        id: SYSTEM_DEFAULTS_SET_ID.to_string(),
        name: "System Junk".to_string(),
        patterns: system_patterns.unwrap_or_else(|| default_system_exclusion_set().patterns),
    };
    let git = ExclusionSetRecord {
        id: GIT_SET_ID.to_string(),
        name: "Git".to_string(),
        patterns: git_patterns.unwrap_or_else(|| default_git_exclusion_set().patterns),
    };
    let program = ExclusionSetRecord {
        id: PROGRAM_SET_ID.to_string(),
        name: "Program".to_string(),
        patterns: program_patterns,
    };

    let mut normalized = vec![system, git, program];
    normalized.extend(custom_sets);
    normalized
}

fn normalize_task_exclusion_set_ids(ids: Vec<String>) -> Vec<String> {
    let mut normalized = Vec::new();
    let mut program_added = false;

    for id in ids {
        if id == PROGRAM_SET_ID || is_legacy_program_set_id(id.as_str()) {
            if !program_added {
                normalized.push(PROGRAM_SET_ID.to_string());
                program_added = true;
            }
            continue;
        }
        normalized.push(id);
    }

    normalized
}

pub(crate) fn normalize_task_records(
    tasks: Vec<SyncTaskRecord>,
) -> Result<Vec<SyncTaskRecord>, ConfigStoreError> {
    tasks
        .into_iter()
        .map(|mut task| -> Result<SyncTaskRecord, ConfigStoreError> {
            task.source_bookmark = normalize_optional_string(task.source_bookmark);
            task.target_bookmark = normalize_optional_string(task.target_bookmark);
            task.source_network_mount = normalize_network_mount(task.source_network_mount)?;
            task.target_network_mount = normalize_network_mount(task.target_network_mount)?;
            task.exclusion_sets = normalize_task_exclusion_set_ids(task.exclusion_sets);
            Ok(task)
        })
        .collect()
}

fn normalize_task_source(task: &SyncTaskRecord) -> String {
    uuid_source_token(
        task.source_type.as_ref(),
        task.source_uuid.as_deref(),
        task.source_uuid_type.as_ref(),
        task.source_sub_path.as_deref(),
    )
    .unwrap_or_else(|| task.source.clone())
}

fn uuid_source_token(
    source_type: Option<&SourceType>,
    uuid: Option<&str>,
    uuid_type: Option<&SourceUuidType>,
    sub_path: Option<&str>,
) -> Option<String> {
    if source_type != Some(&SourceType::Uuid) {
        return None;
    }
    let (uuid, uuid_type) = (uuid?, uuid_type?);
    let prefix = match uuid_type {
        SourceUuidType::Disk => "[DISK_UUID:",
        SourceUuidType::Volume => "[VOLUME_UUID:",
        SourceUuidType::SdCard => "[SD_CARD_CID:",
    };
    Some(format!(
        "{prefix}{uuid}]{}",
        normalize_uuid_sub_path(sub_path.unwrap_or("/"))
    ))
}

/// 기본 소스와 같은 규칙으로 추가 소스를 정규화한다.
pub fn normalize_extra_source(
    extra: ExtraSourceRecord,
) -> Result<ExtraSourceRecord, ConfigStoreError> {
    let mut normalized = extra;
    if let Some(token) = uuid_source_token(
        normalized.source_type.as_ref(),
        normalized.source_uuid.as_deref(),
        normalized.source_uuid_type.as_ref(),
        normalized.source_sub_path.as_deref(),
    ) {
        normalized.source = token;
    }
    if normalized.source.trim().is_empty() {
        return Err(ConfigStoreError::ValidationError {
            message: "Extra task source cannot be empty".to_string(),
        });
    }
    normalized.source_bookmark = normalize_optional_string(normalized.source_bookmark);
    if normalized.source_type != Some(SourceType::Uuid) {
        normalized.source_type = Some(SourceType::Path);
        normalized.source_uuid = None;
        normalized.source_uuid_type = None;
        normalized.source_sub_path = None;
        normalized.source_identity = None;
    } else {
        let sub_path = normalized
            .source_sub_path
            .clone()
            .unwrap_or_else(|| "/".to_string());
        normalized.source_sub_path = Some(normalize_uuid_sub_path(&sub_path));
    }
    Ok(normalized)
}

fn normalize_uuid_sub_path(sub_path: &str) -> String {
    let trimmed = sub_path.trim();
    if trimmed.is_empty() {
        return "/".to_string();
    }
    let leading = if trimmed.starts_with('/') {
        trimmed.to_string()
    } else {
        format!("/{trimmed}")
    };
    let collapsed = leading.replace("//", "/");
    if collapsed.len() > 1 {
        collapsed.trim_end_matches('/').to_string()
    } else {
        collapsed
    }
}

fn should_enable_auto_unmount(task: &SyncTaskRecord) -> bool {
    let source = task.source.trim();
    let is_uuid = task.source_type == Some(SourceType::Uuid)
        || source.starts_with("[DISK_UUID:")
        || source.starts_with("[VOLUME_UUID:")
        || source.starts_with("[SD_CARD_CID:")
        || source.starts_with("[UUID:");
    task.auto_unmount && task.watch_mode && is_uuid
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn build_network_mount(remount_url: &str, username: Option<&str>) -> NetworkMountRecord {
        NetworkMountRecord {
            scheme: NetworkMountScheme::Smb,
            remount_url: remount_url.to_string(),
            username: username.map(ToString::to_string),
            mount_root_path: "/Volumes/share".to_string(),
            relative_path_from_mount_root: ".".to_string(),
            enabled: true,
        }
    }

    #[test]
    fn read_tasks_never_creates_or_rewrites_the_tasks_file() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = ConfigStore::from_config_dir(dir.path().to_path_buf());
        assert!(store.read_tasks().unwrap().is_empty());
        assert!(!store.tasks_file_path().exists());

        std::fs::write(store.tasks_file_path(), "[]\n# hand edit\n").unwrap();
        assert!(store.read_tasks().unwrap().is_empty());
        assert_eq!(
            std::fs::read_to_string(store.tasks_file_path()).unwrap(),
            "[]\n# hand edit\n"
        );
    }

    #[test]
    fn normalize_network_mount_rejects_parent_relative_subpath() {
        let mut mount = build_network_mount("smb://nas.local/share", Some("user"));
        mount.relative_path_from_mount_root = "../secrets".to_string();

        let error = normalize_network_mount(Some(mount)).expect_err("traversal should be rejected");
        assert!(error
            .message()
            .contains("cannot contain parent-directory components"));
    }

    #[test]
    fn normalize_network_mount_collapses_dot_relative_subpath() {
        let mut mount = build_network_mount("smb://nas.local/share", Some("user"));
        mount.relative_path_from_mount_root = "/photos/./raw".to_string();

        let normalized = normalize_network_mount(Some(mount))
            .expect("mount should normalize")
            .expect("mount should remain enabled");
        assert_eq!(normalized.relative_path_from_mount_root, "photos/raw");
    }

    #[test]
    fn normalize_uuid_source_rebuilds_token() {
        let task = normalize_sync_task(SyncTaskRecord {
            id: "task-1".to_string(),
            name: "Task".to_string(),
            source: String::new(),
            target: "/tmp/target".to_string(),
            source_bookmark: None,
            source_network_mount: None,
            target_bookmark: None,
            target_network_mount: None,
            checksum_mode: false,
            verify_after_copy: true,
            exclusion_sets: Vec::new(),
            watch_mode: true,
            auto_unmount: true,
            source_type: Some(SourceType::Uuid),
            source_uuid: Some("disk-a".to_string()),
            source_uuid_type: Some(SourceUuidType::Disk),
            source_sub_path: Some("DCIM".to_string()),
            source_identity: None,
            recurring_schedules: Vec::new(),
            save_rule_id: None,
            extra_sources: Default::default(),
            skip_previously_copied: false,
        })
        .expect("task should normalize");

        assert_eq!(task.source, "[DISK_UUID:disk-a]/DCIM");
        assert!(task.auto_unmount);
    }

    #[test]
    fn source_uuid_type_serializes_sd_card_and_keeps_legacy_values() {
        assert_eq!(
            serde_json::to_string(&SourceUuidType::SdCard).unwrap(),
            "\"sdcard\""
        );
        let parsed: Vec<SourceUuidType> =
            serde_json::from_str(r#"["disk","volume","sdcard"]"#).unwrap();
        assert_eq!(
            parsed,
            vec![
                SourceUuidType::Disk,
                SourceUuidType::Volume,
                SourceUuidType::SdCard
            ]
        );
        // 기존 설정의 sourceIdentity에는 sdCardCid가 없다.
        let identity: SourceIdentitySnapshot =
            serde_json::from_str(r#"{"deviceSerial":"S1","lastSeenDiskUuid":"d"}"#).unwrap();
        assert_eq!(identity.sd_card_cid, None);
    }

    #[test]
    fn normalize_sd_card_source_rebuilds_token() {
        let task = normalize_sync_task(SyncTaskRecord {
            id: "task-1".to_string(),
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
            watch_mode: true,
            auto_unmount: true,
            source_type: None,
            source_uuid: None,
            source_uuid_type: None,
            source_sub_path: None,
            source_identity: None,
            recurring_schedules: Vec::new(),
            save_rule_id: None,
            extra_sources: Default::default(),
            skip_previously_copied: false,
        });
        // source 문자열만 있는 레거시 경로에서도 SD 토큰을 UUID 소스로 인식해야 한다.
        let mut legacy = task.expect("task should normalize");
        legacy.source = "[SD_CARD_CID:39:MTG2c:17826466]/DCIM".to_string();
        legacy.auto_unmount = true;
        assert!(should_enable_auto_unmount(&legacy));

        let mut typed = legacy.clone();
        typed.source = String::new();
        typed.source_type = Some(SourceType::Uuid);
        typed.source_uuid = Some("39:MTG2c:17826466".to_string());
        typed.source_uuid_type = Some(SourceUuidType::SdCard);
        typed.source_sub_path = Some("DCIM".to_string());
        let typed = normalize_sync_task(typed).expect("task should normalize");
        assert_eq!(typed.source, "[SD_CARD_CID:39:MTG2c:17826466]/DCIM");
    }

    #[test]
    fn extra_sources_normalize_like_primary_and_old_records_load_without_them() {
        let record: SyncTaskRecord = serde_json::from_value(serde_json::json!({
            "id": "task-1",
            "name": "Camera",
            "source": "[DISK_UUID:slot-a]/DCIM",
            "target": "/Users/me/Photos",
            "sourceType": "uuid",
            "sourceUuid": "slot-a",
            "sourceUuidType": "disk",
            "sourceSubPath": "DCIM"
        }))
        .expect("record without extraSources should deserialize");
        assert!(record.extra_sources.is_empty());

        let mut with_extras = record;
        with_extras.extra_sources = vec![
            ExtraSourceRecord {
                source: String::new(),
                source_bookmark: Some("  ".to_string()),
                source_type: Some(SourceType::Uuid),
                source_uuid: Some("slot-b".to_string()),
                source_uuid_type: Some(SourceUuidType::Disk),
                source_sub_path: Some("DCIM/".to_string()),
                source_identity: None,
            },
            ExtraSourceRecord {
                source: "/Volumes/CARD3".to_string(),
                source_bookmark: None,
                source_type: None,
                source_uuid: Some("ignored".to_string()),
                source_uuid_type: None,
                source_sub_path: None,
                source_identity: None,
            },
        ];
        let normalized = normalize_sync_task(with_extras).expect("task should normalize");
        assert_eq!(
            normalized.extra_sources[0].source,
            "[DISK_UUID:slot-b]/DCIM"
        );
        assert_eq!(normalized.extra_sources[0].source_bookmark, None);
        assert_eq!(
            normalized.extra_sources[1].source_type,
            Some(SourceType::Path)
        );
        assert_eq!(normalized.extra_sources[1].source_uuid, None);

        let mut empty_extra = normalized;
        empty_extra.extra_sources.push(ExtraSourceRecord {
            source: " ".to_string(),
            source_bookmark: None,
            source_type: None,
            source_uuid: None,
            source_uuid_type: None,
            source_sub_path: None,
            source_identity: None,
        });
        assert!(normalize_sync_task(empty_extra).is_err());
    }

    #[test]
    fn default_exclusion_sets_collapse_to_three_builtins() {
        let defaults = default_exclusion_sets();

        assert_eq!(defaults.len(), 3);
        assert_eq!(defaults[0].id, SYSTEM_DEFAULTS_SET_ID);
        assert_eq!(defaults[1].id, GIT_SET_ID);
        assert_eq!(defaults[2].id, PROGRAM_SET_ID);
        assert!(defaults[0].patterns.iter().any(|pattern| pattern == "._*"));
        assert!(defaults[2]
            .patterns
            .iter()
            .any(|pattern| pattern == ".pnpm-store"));
        assert!(!defaults[2]
            .patterns
            .iter()
            .any(|pattern| pattern == ".pnpm_store"));
    }

    #[test]
    fn normalize_exclusion_sets_merges_legacy_program_sets_and_preserves_custom_order() {
        let normalized = normalize_exclusion_sets(vec![
            ExclusionSetRecord {
                id: "custom-a".to_string(),
                name: "Custom A".to_string(),
                patterns: vec!["custom-a".to_string()],
            },
            ExclusionSetRecord {
                id: "nodejs".to_string(),
                name: "Node".to_string(),
                patterns: vec!["node_modules".to_string(), "custom-node".to_string()],
            },
            ExclusionSetRecord {
                id: "git".to_string(),
                name: "Git Custom".to_string(),
                patterns: vec![".gitignore".to_string(), "git-extra".to_string()],
            },
            ExclusionSetRecord {
                id: "custom-b".to_string(),
                name: "Custom B".to_string(),
                patterns: vec!["custom-b".to_string()],
            },
            ExclusionSetRecord {
                id: "python".to_string(),
                name: "Python".to_string(),
                patterns: vec![
                    "__pycache__".to_string(),
                    ".env".to_string(),
                    "custom-python".to_string(),
                ],
            },
            ExclusionSetRecord {
                id: PROGRAM_SET_ID.to_string(),
                name: "Program".to_string(),
                patterns: vec![".env".to_string(), "custom-program".to_string()],
            },
        ]);

        assert_eq!(
            normalized
                .iter()
                .map(|set| set.id.as_str())
                .collect::<Vec<_>>(),
            vec![
                SYSTEM_DEFAULTS_SET_ID,
                GIT_SET_ID,
                PROGRAM_SET_ID,
                "custom-a",
                "custom-b"
            ]
        );
        assert_eq!(
            normalized[1].patterns,
            vec![".git".to_string(), "git-extra".to_string()]
        );
        assert!(normalized[2]
            .patterns
            .iter()
            .any(|pattern| pattern == "custom-node"));
        assert!(normalized[2]
            .patterns
            .iter()
            .any(|pattern| pattern == "custom-python"));
        assert!(normalized[2]
            .patterns
            .iter()
            .any(|pattern| pattern == ".pnpm-store"));
        assert!(!normalized[2]
            .patterns
            .iter()
            .any(|pattern| pattern == ".env"));
        assert!(!normalized[2]
            .patterns
            .iter()
            .any(|pattern| pattern == ".pnpm_store"));
        assert_eq!(
            normalized[2].patterns.first().map(String::as_str),
            Some("node_modules")
        );
        assert!(normalized[2]
            .patterns
            .windows(2)
            .any(|pair| pair[0] == "node_modules" && pair[1] == ".pnpm"));
        assert_eq!(
            normalized[2].patterns.last().map(String::as_str),
            Some("custom-program")
        );
    }

    #[test]
    fn normalize_task_exclusion_set_ids_collapses_legacy_program_ids() {
        let normalized = normalize_task_exclusion_set_ids(vec![
            "custom-a".to_string(),
            "python".to_string(),
            PROGRAM_SET_ID.to_string(),
            "git".to_string(),
            "rust".to_string(),
            "custom-b".to_string(),
        ]);

        assert_eq!(
            normalized,
            vec![
                "custom-a".to_string(),
                PROGRAM_SET_ID.to_string(),
                "git".to_string(),
                "custom-b".to_string(),
            ]
        );
    }

    #[test]
    fn load_tasks_and_exclusion_sets_normalize_on_disk() {
        let temp = tempdir().expect("tempdir should be created");
        let store = ConfigStore::from_config_dir(temp.path().to_path_buf());
        let exclusion_sets = vec![
            ExclusionSetRecord {
                id: "python".to_string(),
                name: "Python".to_string(),
                patterns: vec!["__pycache__".to_string()],
            },
            ExclusionSetRecord {
                id: "git".to_string(),
                name: "Git".to_string(),
                patterns: vec![".gitignore".to_string()],
            },
            ExclusionSetRecord {
                id: "custom".to_string(),
                name: "Custom".to_string(),
                patterns: vec!["custom".to_string()],
            },
        ];
        let tasks = vec![SyncTaskRecord {
            id: "task-1".to_string(),
            name: "Task".to_string(),
            source: "/tmp/source".to_string(),
            target: "/tmp/target".to_string(),
            source_bookmark: None,
            source_network_mount: None,
            target_bookmark: None,
            target_network_mount: None,
            checksum_mode: false,
            verify_after_copy: true,
            exclusion_sets: vec![
                "python".to_string(),
                "custom".to_string(),
                "rust".to_string(),
            ],
            watch_mode: false,
            auto_unmount: false,
            source_type: None,
            source_uuid: None,
            source_uuid_type: None,
            source_sub_path: None,
            source_identity: None,
            recurring_schedules: Vec::new(),
            save_rule_id: None,
            extra_sources: Default::default(),
            skip_previously_copied: false,
        }];

        store
            .write_yaml_atomic(&store.exclusion_sets_file_path(), &exclusion_sets)
            .expect("should write exclusion sets");
        store
            .write_yaml_atomic(&store.tasks_file_path(), &tasks)
            .expect("should write tasks");

        let loaded_sets = store.load_exclusion_sets().expect("should load sets");
        let loaded_tasks = store.load_tasks().expect("should load tasks");

        assert_eq!(
            loaded_sets
                .iter()
                .map(|set| set.id.as_str())
                .collect::<Vec<_>>(),
            vec![SYSTEM_DEFAULTS_SET_ID, GIT_SET_ID, PROGRAM_SET_ID, "custom"]
        );
        assert_eq!(loaded_sets[1].patterns, vec![".git".to_string()]);
        assert_eq!(
            loaded_tasks[0].exclusion_sets,
            vec![PROGRAM_SET_ID.to_string(), "custom".to_string()]
        );
    }

    #[test]
    fn load_tasks_allows_existing_unsupported_custom_recurring_cron() {
        let temp = tempdir().expect("tempdir should be created");
        let store = ConfigStore::from_config_dir(temp.path().to_path_buf());
        let tasks = vec![SyncTaskRecord {
            id: "task-1".to_string(),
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
            source_type: None,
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
        }];

        store
            .write_yaml_atomic(&store.tasks_file_path(), &tasks)
            .expect("should write tasks");

        let loaded_tasks = store.load_tasks().expect("should load tasks");
        assert_eq!(
            loaded_tasks[0].recurring_schedules[0].cron_expression,
            "*/15 9-17 * * 1-5"
        );
    }

    #[test]
    fn load_tasks_normalizes_empty_bookmarks_to_none() {
        let temp = tempdir().expect("tempdir should be created");
        let store = ConfigStore::from_config_dir(temp.path().to_path_buf());
        let tasks = vec![SyncTaskRecord {
            id: "task-1".to_string(),
            name: "Task".to_string(),
            source: "/tmp/source".to_string(),
            target: "/tmp/target".to_string(),
            source_bookmark: Some(String::new()),
            source_network_mount: None,
            target_bookmark: Some("   ".to_string()),
            target_network_mount: None,
            checksum_mode: false,
            verify_after_copy: true,
            exclusion_sets: Vec::new(),
            watch_mode: false,
            auto_unmount: false,
            source_type: None,
            source_uuid: None,
            source_uuid_type: None,
            source_sub_path: None,
            source_identity: None,
            recurring_schedules: Vec::new(),
            save_rule_id: None,
            extra_sources: Default::default(),
            skip_previously_copied: false,
        }];

        store
            .write_yaml_atomic(&store.tasks_file_path(), &tasks)
            .expect("should write tasks");

        let loaded_tasks = store.load_tasks().expect("should load tasks");
        assert_eq!(loaded_tasks[0].source_bookmark, None);
        assert_eq!(loaded_tasks[0].target_bookmark, None);

        let raw = fs::read_to_string(store.tasks_file_path()).expect("tasks file should exist");
        assert!(!raw.contains("sourceBookmark: ''"));
        assert!(!raw.contains("targetBookmark: \"   \""));
    }

    #[test]
    fn normalize_network_mount_strips_embedded_credentials_and_promotes_username() {
        let normalized = normalize_network_mount(Some(build_network_mount(
            "smb://alice:secret@nas.local/share",
            None,
        )))
        .expect("network mount should normalize")
        .expect("network mount should exist");

        assert_eq!(normalized.remount_url, "smb://nas.local/share");
        assert_eq!(normalized.username.as_deref(), Some("alice"));
    }

    #[test]
    fn load_tasks_scrubs_network_mount_credentials_on_disk() {
        let temp = tempdir().expect("tempdir should be created");
        let store = ConfigStore::from_config_dir(temp.path().to_path_buf());
        let tasks = vec![SyncTaskRecord {
            id: "task-1".to_string(),
            name: "Task".to_string(),
            source: "/Volumes/share/source".to_string(),
            target: "/Volumes/share/target".to_string(),
            source_bookmark: None,
            source_network_mount: Some(build_network_mount(
                "smb://alice:secret@nas.local/share",
                None,
            )),
            target_bookmark: None,
            target_network_mount: Some(build_network_mount(
                "smb://backup-user:target-secret@nas.local/share",
                Some("saved-user"),
            )),
            checksum_mode: false,
            verify_after_copy: true,
            exclusion_sets: Vec::new(),
            watch_mode: false,
            auto_unmount: false,
            source_type: None,
            source_uuid: None,
            source_uuid_type: None,
            source_sub_path: None,
            source_identity: None,
            recurring_schedules: Vec::new(),
            save_rule_id: None,
            extra_sources: Default::default(),
            skip_previously_copied: false,
        }];

        store
            .write_yaml_atomic(&store.tasks_file_path(), &tasks)
            .expect("should write tasks");

        let loaded_tasks = store.load_tasks().expect("should load tasks");
        let source_mount = loaded_tasks[0]
            .source_network_mount
            .as_ref()
            .expect("source network mount should exist");
        let target_mount = loaded_tasks[0]
            .target_network_mount
            .as_ref()
            .expect("target network mount should exist");
        assert_eq!(source_mount.remount_url, "smb://nas.local/share");
        assert_eq!(source_mount.username.as_deref(), Some("alice"));
        assert_eq!(target_mount.remount_url, "smb://nas.local/share");
        assert_eq!(target_mount.username.as_deref(), Some("saved-user"));

        let raw = fs::read_to_string(store.tasks_file_path()).expect("tasks file should exist");
        assert!(!raw.contains("secret@"));
        assert!(!raw.contains("target-secret@"));
        assert!(raw.contains("remountUrl: smb://nas.local/share"));
    }

    #[test]
    fn create_rejects_unsupported_custom_recurring_cron() {
        let error = build_sync_task_record(
            "task-1".to_string(),
            CreateSyncTaskRequest {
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
                source_type: None,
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
        )
        .expect_err("create should reject unsupported custom cron");

        assert!(matches!(error, ConfigStoreError::ValidationError { .. }));
    }

    #[test]
    fn update_rejects_explicit_unsupported_custom_recurring_cron() {
        let task = normalize_sync_task(SyncTaskRecord {
            id: "task-1".to_string(),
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
            source_type: None,
            source_uuid: None,
            source_uuid_type: None,
            source_sub_path: None,
            source_identity: None,
            recurring_schedules: Vec::new(),
            save_rule_id: None,
            extra_sources: Default::default(),
            skip_previously_copied: false,
        })
        .expect("task should normalize");

        let error = apply_sync_task_update(
            task,
            &UpdateSyncTaskRequest {
                task_id: "task-1".to_string(),
                recurring_schedules: Some(vec![RecurringScheduleRecord {
                    id: "schedule-1".to_string(),
                    cron_expression: "*/15 9-17 * * 1-5".to_string(),
                    timezone: "Asia/Seoul".to_string(),
                    enabled: true,
                    checksum_mode: false,
                    retention_count: 20,
                }]),
                ..UpdateSyncTaskRequest::default()
            },
        )
        .expect_err("explicit recurring schedule update should reject unsupported custom cron");

        assert!(matches!(error, ConfigStoreError::ValidationError { .. }));
    }

    #[test]
    fn update_rejects_invalid_recurring_schedule_id() {
        let task = normalize_sync_task(SyncTaskRecord {
            id: "task-1".to_string(),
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
            source_type: None,
            source_uuid: None,
            source_uuid_type: None,
            source_sub_path: None,
            source_identity: None,
            recurring_schedules: Vec::new(),
            save_rule_id: None,
            extra_sources: Default::default(),
            skip_previously_copied: false,
        })
        .expect("task should normalize");

        let error = apply_sync_task_update(
            task,
            &UpdateSyncTaskRequest {
                task_id: "task-1".to_string(),
                recurring_schedules: Some(vec![RecurringScheduleRecord {
                    id: "../../schedule".to_string(),
                    cron_expression: "15 9 * * 1,3".to_string(),
                    timezone: "Asia/Seoul".to_string(),
                    enabled: true,
                    checksum_mode: false,
                    retention_count: 20,
                }]),
                ..UpdateSyncTaskRequest::default()
            },
        )
        .expect_err("invalid recurring schedule id should be rejected");

        assert!(matches!(error, ConfigStoreError::ValidationError { .. }));
    }

    #[test]
    fn update_sanitizes_network_mount_credentials() {
        let task = normalize_sync_task(SyncTaskRecord {
            id: "task-1".to_string(),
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
            source_type: None,
            source_uuid: None,
            source_uuid_type: None,
            source_sub_path: None,
            source_identity: None,
            recurring_schedules: Vec::new(),
            save_rule_id: None,
            extra_sources: Default::default(),
            skip_previously_copied: false,
        })
        .expect("task should normalize");

        let updated = apply_sync_task_update(
            task,
            &UpdateSyncTaskRequest {
                task_id: "task-1".to_string(),
                source_network_mount: Some(build_network_mount(
                    "smb://alice:secret@nas.local/share",
                    None,
                )),
                target_network_mount: Some(build_network_mount(
                    "smb://backup-user:target-secret@nas.local/share",
                    Some("saved-user"),
                )),
                ..UpdateSyncTaskRequest::default()
            },
        )
        .expect("network mount update should normalize");

        let source_mount = updated
            .source_network_mount
            .as_ref()
            .expect("source network mount should exist");
        let target_mount = updated
            .target_network_mount
            .as_ref()
            .expect("target network mount should exist");
        assert_eq!(source_mount.remount_url, "smb://nas.local/share");
        assert_eq!(source_mount.username.as_deref(), Some("alice"));
        assert_eq!(target_mount.remount_url, "smb://nas.local/share");
        assert_eq!(target_mount.username.as_deref(), Some("saved-user"));
    }

    #[test]
    fn update_preserves_existing_unsupported_custom_recurring_cron_when_omitted() {
        let task = normalize_sync_task(SyncTaskRecord {
            id: "task-1".to_string(),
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
            source_type: None,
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
        })
        .expect("task should normalize");

        let updated = apply_sync_task_update(
            task,
            &UpdateSyncTaskRequest {
                task_id: "task-1".to_string(),
                name: Some("Task Updated".to_string()),
                ..UpdateSyncTaskRequest::default()
            },
        )
        .expect("update should preserve omitted recurring schedules");

        assert_eq!(updated.name, "Task Updated");
        assert_eq!(updated.recurring_schedules.len(), 1);
        assert_eq!(
            updated.recurring_schedules[0].cron_expression,
            "*/15 9-17 * * 1-5"
        );
    }

    #[test]
    fn load_settings_backfills_missing_mcp_auth_token() {
        let temp = tempdir().expect("tempdir should be created");
        let store = ConfigStore::from_config_dir(temp.path().to_path_buf());
        fs::create_dir_all(store.config_dir()).expect("config dir should exist");
        fs::write(
            store.settings_file_path(),
            "language: en\nmcpEnabled: true\n",
        )
        .expect("legacy settings should be written");

        let settings = store.load_settings().expect("settings should load");

        let token = settings
            .mcp_auth_token
            .as_deref()
            .expect("mcp auth token should be generated");
        assert!(token.starts_with("swmcp_"));
        assert_eq!(token.len(), 70);

        let persisted =
            fs::read_to_string(store.settings_file_path()).expect("settings file should exist");
        assert!(persisted.contains("mcpAuthToken:"));
        assert!(persisted.contains(token));
    }

    #[test]
    fn regenerate_mcp_auth_token_replaces_existing_value() {
        let temp = tempdir().expect("tempdir should be created");
        let store = ConfigStore::from_config_dir(temp.path().to_path_buf());

        let initial = store.load_settings().expect("settings should load");
        let initial_token = initial
            .mcp_auth_token
            .clone()
            .expect("initial token should be present");

        let regenerated = store
            .regenerate_mcp_auth_token()
            .expect("token should regenerate");
        let next_token = regenerated
            .mcp_auth_token
            .expect("regenerated token should be present");

        assert_ne!(initial_token, next_token);
        assert!(next_token.starts_with("swmcp_"));
    }

    #[test]
    fn save_rule_templates_default_to_built_ins_and_persist_custom_ones() {
        let temp = tempdir().expect("tempdir");
        let store = ConfigStore::from_config_dir(temp.path().to_path_buf());

        let templates = store
            .load_save_rule_templates()
            .expect("templates should load");
        assert_eq!(templates.len(), save_rules::built_in_templates().len());
        assert!(templates.iter().all(|template| template.built_in));
        assert!(store.save_rule_templates_file_path().exists());

        let mut custom = templates[0].clone();
        custom.id = "my-rule".to_string();
        custom.name = "My rule".to_string();
        custom.built_in = true; // ID 기준으로 정규화되어 false가 되어야 한다
        custom.rules[0].extensions = vec![".ARW".to_string()];
        let mut next = templates.clone();
        next.push(custom);
        store
            .save_save_rule_templates(&next)
            .expect("templates should save");

        let reloaded = store
            .load_save_rule_templates()
            .expect("templates should reload");
        let mine = reloaded
            .iter()
            .find(|template| template.id == "my-rule")
            .expect("custom template");
        assert!(!mine.built_in);
        assert_eq!(mine.rules[0].extensions, vec!["arw".to_string()]);
        validate_save_rule_templates(&reloaded).expect("valid");

        let mut duplicated = reloaded.clone();
        duplicated.push(reloaded[0].clone());
        assert!(validate_save_rule_templates(&duplicated).is_err());
    }

    #[test]
    fn sync_task_update_keeps_clears_or_sets_save_rule_id() {
        let task = normalize_sync_task(SyncTaskRecord {
            id: "task-1".to_string(),
            name: "Task".to_string(),
            source: "/src".to_string(),
            source_bookmark: None,
            source_network_mount: None,
            target: "/dst".to_string(),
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
            save_rule_id: Some("  camera-by-type ".to_string()),
            extra_sources: Default::default(),
            skip_previously_copied: false,
        })
        .expect("task should normalize");
        assert_eq!(task.save_rule_id.as_deref(), Some("camera-by-type"));

        let keep: UpdateSyncTaskRequest =
            serde_json::from_value(serde_json::json!({ "taskId": "task-1", "name": "Renamed" }))
                .expect("payload");
        let kept = apply_sync_task_update(task.clone(), &keep).expect("update");
        assert_eq!(kept.save_rule_id.as_deref(), Some("camera-by-type"));

        let clear: UpdateSyncTaskRequest =
            serde_json::from_value(serde_json::json!({ "taskId": "task-1", "saveRuleId": null }))
                .expect("payload");
        let cleared = apply_sync_task_update(task.clone(), &clear).expect("update");
        assert_eq!(cleared.save_rule_id, None);

        let set: UpdateSyncTaskRequest = serde_json::from_value(
            serde_json::json!({ "taskId": "task-1", "saveRuleId": "camera-by-date" }),
        )
        .expect("payload");
        let updated = apply_sync_task_update(task, &set).expect("update");
        assert_eq!(updated.save_rule_id.as_deref(), Some("camera-by-date"));
    }

    // --- 누락 테스트 감사에서 더한 테스트: 손상된 파일·읽기 오류·이전 형식 파일 ---

    fn store_in(dir: &tempfile::TempDir) -> ConfigStore {
        ConfigStore::from_config_dir(dir.path().join("config"))
    }

    fn assert_parse_error(error: ConfigStoreError, path: &Path, raw: &str) {
        match error {
            ConfigStoreError::ParseError {
                file_path,
                raw_content,
                line,
                message,
                ..
            } => {
                assert_eq!(file_path, path.to_string_lossy());
                assert_eq!(raw_content, raw);
                assert!(line.is_some(), "parse error should carry a line number");
                assert!(!message.is_empty());
            }
            other => panic!("expected ParseError, got {other:?}"),
        }
    }

    #[test]
    fn corrupt_config_files_report_parse_error_and_are_left_untouched() {
        let temp = tempdir().unwrap();
        let store = store_in(&temp);
        fs::create_dir_all(store.config_dir()).unwrap();

        let corrupt_settings = "language: ko\ntheme: [unclosed\nmaxLogLines: 500\n";
        fs::write(store.settings_file_path(), corrupt_settings).unwrap();
        assert_parse_error(
            store.load_settings().unwrap_err(),
            &store.settings_file_path(),
            corrupt_settings,
        );

        // 문법은 맞지만 타입이 틀린 값.
        let wrong_type = "language: ko\nmaxLogLines: many\n";
        fs::write(store.settings_file_path(), wrong_type).unwrap();
        assert_parse_error(
            store.load_settings().unwrap_err(),
            &store.settings_file_path(),
            wrong_type,
        );
        // 손상된 파일을 기본값으로 덮어쓰면 사용자가 고칠 기회를 잃는다.
        assert_eq!(
            fs::read_to_string(store.settings_file_path()).unwrap(),
            wrong_type
        );

        let corrupt_tasks = "- id: task-1\n  name: Card\n  source: /src\n";
        fs::write(store.tasks_file_path(), corrupt_tasks).unwrap();
        assert_parse_error(
            store.load_tasks().unwrap_err(),
            &store.tasks_file_path(),
            corrupt_tasks,
        );
        assert_parse_error(
            store.read_tasks().unwrap_err(),
            &store.tasks_file_path(),
            corrupt_tasks,
        );
        assert_eq!(
            fs::read_to_string(store.tasks_file_path()).unwrap(),
            corrupt_tasks
        );

        let corrupt_sets = "sets: not-a-list\n";
        fs::write(store.exclusion_sets_file_path(), corrupt_sets).unwrap();
        assert_parse_error(
            store.load_exclusion_sets().unwrap_err(),
            &store.exclusion_sets_file_path(),
            corrupt_sets,
        );
        assert_eq!(
            fs::read_to_string(store.exclusion_sets_file_path()).unwrap(),
            corrupt_sets
        );

        let corrupt_templates = "- id: custom\n  rules: 3\n";
        fs::write(store.save_rule_templates_file_path(), corrupt_templates).unwrap();
        assert_parse_error(
            store.load_save_rule_templates().unwrap_err(),
            &store.save_rule_templates_file_path(),
            corrupt_templates,
        );
        assert_eq!(
            fs::read_to_string(store.save_rule_templates_file_path()).unwrap(),
            corrupt_templates
        );
    }

    #[test]
    fn parse_error_serializes_with_type_tag_for_the_frontend() {
        let temp = tempdir().unwrap();
        let store = store_in(&temp);
        fs::create_dir_all(store.config_dir()).unwrap();
        fs::write(store.settings_file_path(), "theme: purple\n").unwrap();

        let error = store.load_settings().unwrap_err();
        let payload: serde_json::Value =
            serde_json::from_str(&error.to_tauri_error_string()).unwrap();
        assert_eq!(payload["type"], "PARSE_ERROR");
        assert_eq!(payload["raw_content"], "theme: purple\n");
        assert_eq!(
            payload["file_path"],
            store.settings_file_path().to_string_lossy().as_ref()
        );
        assert_eq!(payload["message"], error.message());
    }

    #[cfg(unix)]
    #[test]
    fn unreadable_config_file_reports_io_error_and_is_not_replaced_by_defaults() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempdir().unwrap();
        let store = store_in(&temp);
        fs::create_dir_all(store.config_dir()).unwrap();
        let path = store.settings_file_path();
        fs::write(&path, "language: ko\n").unwrap();

        fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
        let settings_result = store.load_settings();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();

        match settings_result.unwrap_err() {
            ConfigStoreError::IoError { message, file_path } => {
                assert!(message.contains("Failed to read config file"));
                assert_eq!(file_path.as_deref(), Some(path.to_string_lossy().as_ref()));
            }
            other => panic!("expected IoError, got {other:?}"),
        }
        assert_eq!(fs::read_to_string(&path).unwrap(), "language: ko\n");

        let tasks_path = store.tasks_file_path();
        fs::write(&tasks_path, "[]\n").unwrap();
        fs::set_permissions(&tasks_path, fs::Permissions::from_mode(0o000)).unwrap();
        let read_result = store.read_tasks();
        let load_result = store.load_tasks();
        fs::set_permissions(&tasks_path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(matches!(
            read_result.unwrap_err(),
            ConfigStoreError::IoError { .. }
        ));
        assert!(matches!(
            load_result.unwrap_err(),
            ConfigStoreError::IoError { .. }
        ));
        assert_eq!(fs::read_to_string(&tasks_path).unwrap(), "[]\n");
    }

    #[cfg(unix)]
    #[test]
    fn read_only_config_dir_reports_io_error_instead_of_panicking() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempdir().unwrap();
        let store = store_in(&temp);
        fs::create_dir_all(store.config_dir()).unwrap();

        fs::set_permissions(store.config_dir(), fs::Permissions::from_mode(0o555)).unwrap();
        let load_result = store.load_settings();
        let save_result = store.save_tasks(&[]);
        fs::set_permissions(store.config_dir(), fs::Permissions::from_mode(0o755)).unwrap();

        assert!(matches!(
            load_result.unwrap_err(),
            ConfigStoreError::IoError { .. }
        ));
        assert!(matches!(
            save_result.unwrap_err(),
            ConfigStoreError::IoError { .. }
        ));
        assert!(!store.settings_file_path().exists());
        assert!(!store.tasks_file_path().exists());
    }

    #[test]
    fn missing_or_blank_files_are_created_with_defaults() {
        let temp = tempdir().unwrap();
        let store = store_in(&temp);
        // 설정 폴더 자체가 없는 첫 실행.
        assert!(!store.config_dir().exists());

        let settings = store.load_settings().unwrap();
        assert_eq!(settings.language, "en");
        assert_eq!(settings.theme, ThemeMode::System);
        assert!(settings.notifications);
        assert_eq!(settings.max_log_lines, DEFAULT_MAX_LOG_LINES);
        assert_eq!(settings.close_action, CloseAction::Quit);
        assert_eq!(settings.update_channel, UpdateChannel::Stable);
        assert!(!settings.mcp_enabled);
        assert!(settings.mcp_auth_token.is_some());
        assert!(store.load_tasks().unwrap().is_empty());
        assert_eq!(store.load_exclusion_sets().unwrap().len(), 3);
        assert_eq!(
            store.load_save_rule_templates().unwrap().len(),
            save_rules::built_in_templates().len()
        );
        for path in [
            store.settings_file_path(),
            store.tasks_file_path(),
            store.exclusion_sets_file_path(),
            store.save_rule_templates_file_path(),
        ] {
            assert!(path.exists(), "{path:?} should be created");
        }

        // 내용이 빈(공백만 있는) 파일도 기본값으로 채운다.
        fs::write(store.settings_file_path(), " \n\t\n").unwrap();
        fs::write(store.tasks_file_path(), "\n").unwrap();
        fs::write(store.exclusion_sets_file_path(), "").unwrap();
        assert_eq!(store.load_settings().unwrap().language, "en");
        assert!(store.read_tasks().unwrap().is_empty());
        assert!(store.load_tasks().unwrap().is_empty());
        assert_eq!(store.load_exclusion_sets().unwrap().len(), 3);
        assert!(fs::read_to_string(store.settings_file_path())
            .unwrap()
            .contains("language: en"));
    }

    #[test]
    fn old_settings_file_keeps_its_values_and_backfills_new_fields() {
        let temp = tempdir().unwrap();
        let store = store_in(&temp);
        fs::create_dir_all(store.config_dir()).unwrap();
        // 초기 버전이 쓴 파일: 이후 추가된 필드가 없고, 지금은 쓰지 않는 필드가 남아 있다.
        fs::write(
            store.settings_file_path(),
            "language: ko\ntheme: dark\nnotifications: false\nremovedLegacyOption: true\n",
        )
        .unwrap();

        let settings = store.load_settings().unwrap();
        assert_eq!(settings.language, "ko");
        assert_eq!(settings.theme, ThemeMode::Dark);
        assert!(!settings.notifications);
        assert!(matches!(settings.data_unit_system, DataUnitSystem::Binary));
        assert_eq!(settings.max_log_lines, DEFAULT_MAX_LOG_LINES);
        assert_eq!(settings.close_action, CloseAction::Quit);
        assert_eq!(settings.update_channel, UpdateChannel::Stable);
        assert_eq!(settings.state_location, "");
        assert_eq!(settings.state_location_bookmark, None);
        assert!(!settings.mcp_enabled);

        let persisted = fs::read_to_string(store.settings_file_path()).unwrap();
        assert!(persisted.contains("language: ko"));
        assert!(persisted.contains("theme: dark"));
        assert!(persisted.contains("maxLogLines:"));
        assert!(persisted.contains("updateChannel: stable"));
        assert!(!persisted.contains("removedLegacyOption"));
    }

    #[test]
    fn loading_unchanged_settings_is_stable_and_does_not_rewrite_the_file() {
        let temp = tempdir().unwrap();
        let store = store_in(&temp);
        let first = store.load_settings().unwrap();
        let path = store.settings_file_path();
        let before = fs::read_to_string(&path).unwrap();
        let pinned = filetime::FileTime::from_unix_time(1_700_000_000, 0);
        filetime::set_file_mtime(&path, pinned).unwrap();

        let second = store.load_settings().unwrap();

        // 토큰이 매번 새로 만들어지면 실행 중인 MCP 클라이언트 인증이 끊긴다.
        assert_eq!(first.mcp_auth_token, second.mcp_auth_token);
        assert_eq!(fs::read_to_string(&path).unwrap(), before);
        assert_eq!(
            filetime::FileTime::from_last_modification_time(&fs::metadata(&path).unwrap()),
            pinned,
            "unchanged settings must not be rewritten"
        );
    }

    #[test]
    fn blank_settings_bookmark_and_token_are_normalized_on_load() {
        let temp = tempdir().unwrap();
        let store = store_in(&temp);
        fs::create_dir_all(store.config_dir()).unwrap();
        fs::write(
            store.settings_file_path(),
            "language: en\nstateLocationBookmark: '   '\nmcpAuthToken: '  '\n",
        )
        .unwrap();

        let settings = store.load_settings().unwrap();
        assert_eq!(settings.state_location_bookmark, None);
        let token = settings.mcp_auth_token.expect("blank token is regenerated");
        assert!(token.starts_with("swmcp_"));
    }

    #[test]
    fn minimal_legacy_task_record_loads_with_defaults_and_round_trips() {
        let temp = tempdir().unwrap();
        let store = store_in(&temp);
        fs::create_dir_all(store.config_dir()).unwrap();
        fs::write(
            store.tasks_file_path(),
            "- id: task-1\n  name: Card import\n  source: /Volumes/CARD\n  target: /Users/me/Photos\n  unknownOldField: 1\n",
        )
        .unwrap();

        let tasks = store.load_tasks().unwrap();
        assert_eq!(tasks.len(), 1);
        let task = &tasks[0];
        assert_eq!(task.id, "task-1");
        assert_eq!(task.source, "/Volumes/CARD");
        assert!(!task.checksum_mode);
        assert!(task.verify_after_copy, "verify defaults to on");
        assert!(!task.watch_mode);
        assert!(!task.auto_unmount);
        assert!(!task.skip_previously_copied);
        assert_eq!(task.source_type, None);
        assert_eq!(task.save_rule_id, None);
        assert!(task.exclusion_sets.is_empty());
        assert!(task.extra_sources.is_empty());
        assert!(task.recurring_schedules.is_empty());

        // 정규화된 내용이 다시 쓰이고, 그 파일을 다시 읽어도 같은 결과가 나온다.
        let persisted = fs::read_to_string(store.tasks_file_path()).unwrap();
        assert!(persisted.contains("verifyAfterCopy: true"));
        assert!(!persisted.contains("unknownOldField"));
        let reloaded = store.load_tasks().unwrap();
        assert_eq!(reloaded.len(), 1);
        assert_eq!(reloaded[0].name, "Card import");
        assert_eq!(fs::read_to_string(store.tasks_file_path()).unwrap(), persisted);
    }

    #[test]
    fn settings_patch_changes_only_provided_fields_in_both_apply_paths() {
        let mut base = default_settings();
        base.language = "ko".to_string();
        base.state_location_bookmark = Some("bookmark-data".to_string());
        base.mcp_auth_token = Some("swmcp_existing".to_string());

        let untouched = apply_settings_patch(base.clone(), SettingsPatch::default());
        assert_eq!(untouched.language, "ko");
        assert_eq!(
            untouched.state_location_bookmark.as_deref(),
            Some("bookmark-data")
        );

        let patch = SettingsPatch {
            theme: Some(ThemeMode::Dark),
            max_log_lines: Some(123),
            // 빈 북마크는 "지우기"다.
            state_location_bookmark: Some("  ".to_string()),
            update_channel: Some(UpdateChannel::Beta),
            ..SettingsPatch::default()
        };
        let mut via_method = base.clone();
        patch.apply_to(&mut via_method);
        let via_function = apply_settings_patch(base, patch);

        for patched in [&via_method, &via_function] {
            assert_eq!(patched.language, "ko");
            assert_eq!(patched.theme, ThemeMode::Dark);
            assert_eq!(patched.max_log_lines, 123);
            assert_eq!(patched.state_location_bookmark, None);
            assert_eq!(patched.update_channel, UpdateChannel::Beta);
            assert!(patched.notifications);
            // 패치로는 인증 토큰을 바꿀 수 없다.
            assert_eq!(patched.mcp_auth_token.as_deref(), Some("swmcp_existing"));
        }
    }

    #[test]
    fn atomic_save_replaces_file_and_leaves_no_temp_files_behind() {
        let temp = tempdir().unwrap();
        let store = store_in(&temp);
        let mut settings = store.load_settings().unwrap();
        settings.language = "ja".to_string();
        store.save_settings(&settings).unwrap();
        settings.language = "ko".to_string();
        store.save_settings(&settings).unwrap();

        assert_eq!(store.load_settings().unwrap().language, "ko");
        let mut names: Vec<String> = fs::read_dir(store.config_dir())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        names.sort();
        assert_eq!(names, vec![SETTINGS_FILE_NAME.to_string()]);
    }
}
