use anyhow::Result;
use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};
use schemars::JsonSchema;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

pub struct FolderWatcher {
    _watcher: RecommendedWatcher,
}

impl FolderWatcher {
    pub fn new(path: PathBuf, callback: impl Fn(Event) + Send + 'static) -> Result<Self> {
        let mut watcher = notify::recommended_watcher(move |res| {
            if let Ok(event) = res {
                callback(event);
            }
        })?;

        watcher.watch(&path, RecursiveMode::Recursive)?;

        Ok(Self { _watcher: watcher })
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, JsonSchema)]
pub struct VolumeInfo {
    pub name: String,
    pub path: PathBuf,
    pub mount_point: PathBuf,
    pub total_bytes: Option<u64>,
    pub available_bytes: Option<u64>,
    pub is_network: bool,
    pub is_removable: bool,
    /// 파일시스템 UUID (포맷 시 변경될 수 있음)
    pub volume_uuid: Option<String>,
    /// 파티션/미디어 UUID (재포맷·재파티셔닝 시 변경될 수 있음)
    pub disk_uuid: Option<String>,
    pub device_serial: Option<String>,
    pub media_uuid: Option<String>,
    pub device_guid: Option<String>,
    pub transport_serial: Option<String>,
    pub bus_protocol: Option<String>,
    pub filesystem_name: Option<String>,
    /// 내장 SD 슬롯 카드의 CID 식별자 ("MID:PNM:PSN"). 포맷해도 변하지 않는다.
    #[serde(default)]
    pub sd_card_cid: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct VolumeMetadata {
    volume_uuid: Option<String>,
    disk_uuid: Option<String>,
    device_serial: Option<String>,
    media_uuid: Option<String>,
    device_guid: Option<String>,
    transport_serial: Option<String>,
    bus_protocol: Option<String>,
    filesystem_name: Option<String>,
    sd_card_cid: Option<String>,
    volume_name: Option<String>,
    device_identifier: Option<String>,
    parent_whole_disk: Option<String>,
    internal: Option<bool>,
    ejectable: Option<bool>,
    removable_media: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct IoRegistryIdentity {
    device_serial: Option<String>,
    media_uuid: Option<String>,
    device_guid: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct UsbMassStorageIdentity {
    device_serial: Option<String>,
    transport_serial: Option<String>,
}

pub struct DiskMonitor;

impl Default for DiskMonitor {
    fn default() -> Self {
        Self
    }
}

impl DiskMonitor {
    pub fn new() -> Self {
        Self
    }

    /// 마운트 포인트 메타데이터를 획득합니다.
    /// `diskutil info -plist <mount_point>` 명령을 사용합니다.
    fn get_volume_metadata(mount_point: &Path) -> Option<VolumeMetadata> {
        let output = Command::new("diskutil")
            .arg("info")
            .arg("-plist")
            .arg(mount_point)
            .output();

        let Ok(output) = output else {
            return None;
        };

        if !output.status.success() {
            return None;
        }

        Self::parse_volume_metadata_from_plist(&output.stdout)
    }

    /// `diskutil info -plist` 출력(XML) 파싱 로직 (순수 함수)
    /// 테스트를 위해 분리됨
    fn parse_volume_metadata_from_plist(data: &[u8]) -> Option<VolumeMetadata> {
        let value = plist::from_bytes::<plist::Value>(data).ok()?;
        let dict = value.as_dictionary()?;
        Some(VolumeMetadata {
            volume_uuid: plist_string(dict, "VolumeUUID"),
            disk_uuid: plist_string(dict, "DiskUUID")
                .or_else(|| plist_string(dict, "DiskPartitionUUID")),
            device_serial: plist_nested_string(dict, &["DeviceCharacteristics", "Serial Number"]),
            media_uuid: plist_string(dict, "MediaUUID"),
            device_guid: plist_data_or_string(dict, "DeviceGUID"),
            transport_serial: plist_string(dict, "USB Serial Number")
                .or_else(|| plist_nested_string(dict, &["USB Device Info", "USB Serial Number"])),
            bus_protocol: plist_string(dict, "BusProtocol"),
            filesystem_name: plist_string(dict, "FilesystemName"),
            sd_card_cid: None,
            volume_name: plist_string(dict, "VolumeName"),
            device_identifier: plist_string(dict, "DeviceIdentifier"),
            parent_whole_disk: plist_string(dict, "ParentWholeDisk"),
            internal: parse_optional_bool(dict, "Internal"),
            ejectable: parse_optional_bool(dict, "Ejectable"),
            removable_media: parse_optional_bool(dict, "RemovableMedia"),
        })
    }

    /// 볼륨 목록을 조회합니다.
    ///
    /// macOS 마운트 테이블(getmntinfo_r_np)을 기준으로 사용자 노출 볼륨을 열거합니다.
    /// 네트워크 마운트는 목록에 포함하지만 용량은 계산하지 않습니다.
    pub fn list_volumes(&self) -> Result<Vec<VolumeInfo>> {
        let mount_entries = list_mount_entries()?;
        let io_registry_identities = load_io_registry_identities();
        let usb_mass_storage_identities = load_usb_mass_storage_identities();
        let sd_card_cids = load_sd_card_cids();
        let mut volumes = Vec::new();

        for entry in mount_entries {
            if !is_user_visible_mount(&entry.mount_point, entry.flags) {
                continue;
            }

            let is_network = is_network_mount(entry.flags);
            // 로컬 볼륨에서만 diskutil 메타데이터를 조회한다.
            let metadata = if is_network {
                None
            } else {
                Self::get_volume_metadata(&entry.mount_point).map(|metadata| {
                    enrich_volume_metadata(
                        metadata,
                        &io_registry_identities,
                        &usb_mass_storage_identities,
                        &sd_card_cids,
                    )
                })
            };
            let is_removable = is_removable_mount(&entry, is_network, metadata.as_ref());
            volumes.push(volume_info_from_mount(
                &entry,
                is_network,
                is_removable,
                metadata.unwrap_or_default(),
            ));
        }

        Ok(volumes)
    }

    /// Get only removable volumes (USB, SD cards, external drives)
    /// Filters out Time Machine and system volumes
    pub fn get_removable_volumes(&self) -> Result<Vec<VolumeInfo>> {
        let all_volumes = self.list_volumes()?;
        Ok(all_volumes.into_iter().filter(|v| v.is_removable).collect())
    }

    /// Removable 디스크를 언마운트합니다.
    /// macOS의 diskutil 명령을 사용합니다.
    pub fn unmount_volume(path: &Path) -> Result<()> {
        use crate::path_validation::{validate_path, verify_path_exists};
        use std::process::Command;
        use std::thread;
        use std::time::Duration;

        // 1. Convert to string, reject if invalid UTF-8 or contains null
        let path_str = path
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("Invalid path: contains non-UTF-8 characters"))?;

        // 2. Use existing validation module
        validate_path(path_str).map_err(|e| anyhow::anyhow!("Path validation failed: {}", e))?;

        // 3. Verify path exists and is accessible
        verify_path_exists(path).map_err(|e| anyhow::anyhow!("Path verification failed: {}", e))?;

        // 4. Additional validation: must be under /Volumes
        if !path_str.starts_with("/Volumes/") {
            return Err(anyhow::anyhow!(
                "Invalid volume path: must be under /Volumes, got: {}",
                path_str
            ));
        }

        // 5. Validate no shell metacharacters
        if path_str.contains('|')
            || path_str.contains('&')
            || path_str.contains(';')
            || path_str.contains('$')
            || path_str.contains('`')
            || path_str.contains('\n')
        {
            return Err(anyhow::anyhow!("Path contains shell metacharacters"));
        }

        let removable_volumes = Self::new().get_removable_volumes()?;
        let removable_mount_root = find_matching_removable_mount_root(path, &removable_volumes)
            .ok_or_else(|| anyhow::anyhow!("Unmount denied: not a mounted removable volume"))?;

        let max_retries = 3;
        let mut last_error = String::new();

        for attempt in 1..=max_retries {
            // 6. Pass PathBuf directly, not string (safer)
            let output = Command::new("diskutil")
                .arg("unmount")
                .arg(&removable_mount_root) // Always unmount by resolved removable root
                .output()
                .map_err(|e| anyhow::anyhow!("diskutil execution failed: {}", e))?;

            if output.status.success() {
                return Ok(());
            }

            let stderr = String::from_utf8_lossy(&output.stderr).to_string();

            // 7. Validate error message doesn't contain injection indicators
            if stderr.contains("shell") || stderr.contains("syntax error") {
                return Err(anyhow::anyhow!("Potential command injection detected"));
            }

            last_error = stderr;

            if attempt < max_retries {
                thread::sleep(Duration::from_secs(1));
            }
        }

        Err(anyhow::anyhow!(
            "Unmount failed ({} attempts): {}",
            max_retries,
            last_error
        ))
    }
}

#[derive(Debug, Clone)]
struct MountEntry {
    mount_point: PathBuf,
    mount_from: String,
    flags: u32,
    block_size: u64,
    blocks: u64,
    blocks_available: u64,
}

const ROOT_MOUNT: &str = "/";
const VOLUMES_ROOT: &str = "/Volumes/";

fn parse_optional_bool(dict: &plist::Dictionary, key: &str) -> Option<bool> {
    dict.get(key).and_then(|value| {
        if let Some(boolean) = value.as_boolean() {
            return Some(boolean);
        }

        value
            .as_string()
            .and_then(|s| match s.trim().to_ascii_lowercase().as_str() {
                "true" | "yes" | "1" => Some(true),
                "false" | "no" | "0" => Some(false),
                _ => None,
            })
    })
}

fn normalize_optional_string(value: Option<String>) -> Option<String> {
    value.and_then(|raw| {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    })
}

fn first_non_empty(values: impl IntoIterator<Item = Option<String>>) -> Option<String> {
    values.into_iter().find_map(normalize_optional_string)
}

fn plist_string(dict: &plist::Dictionary, key: &str) -> Option<String> {
    normalize_optional_string(
        dict.get(key)
            .and_then(|value| value.as_string())
            .map(|value| value.to_string()),
    )
}

fn plist_nested_string(dict: &plist::Dictionary, path: &[&str]) -> Option<String> {
    let mut value = plist::Value::Dictionary(dict.clone());
    for key in path {
        let next = value.as_dictionary()?.get(key)?.clone();
        value = next;
    }
    normalize_optional_string(value.as_string().map(|value| value.to_string()))
}

fn plist_data_or_string(dict: &plist::Dictionary, key: &str) -> Option<String> {
    if let Some(string_value) = plist_string(dict, key) {
        return Some(string_value);
    }

    dict.get(key)
        .and_then(|value| value.as_data())
        .map(|bytes| {
            bytes
                .iter()
                .map(|byte| format!("{byte:02X}"))
                .collect::<String>()
        })
        .and_then(|value| normalize_optional_string(Some(value)))
}

fn plist_children(dict: &plist::Dictionary) -> &[plist::Value] {
    dict.get("IORegistryEntryChildren")
        .and_then(|value| value.as_array())
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

fn load_ioreg_plist(args: &[&str]) -> Option<plist::Value> {
    let output = Command::new("ioreg").args(args).output().ok()?;
    if !output.status.success() {
        return None;
    }
    plist::from_bytes::<plist::Value>(&output.stdout).ok()
}

fn merge_io_registry_identity(current: &mut IoRegistryIdentity, next: &IoRegistryIdentity) {
    current.device_serial = current
        .device_serial
        .clone()
        .or_else(|| next.device_serial.clone());
    current.media_uuid = current
        .media_uuid
        .clone()
        .or_else(|| next.media_uuid.clone());
    current.device_guid = current
        .device_guid
        .clone()
        .or_else(|| next.device_guid.clone());
}

fn collect_io_registry_identities(
    node: &plist::Value,
    inherited_device_serial: Option<String>,
    identities: &mut HashMap<String, IoRegistryIdentity>,
) {
    let Some(dict) = node.as_dictionary() else {
        return;
    };

    let current_device_serial = first_non_empty([
        inherited_device_serial,
        plist_nested_string(dict, &["Device Characteristics", "Serial Number"]),
        plist_string(dict, "Serial Number"),
        plist_string(dict, "INQUIRY Unit Serial Number"),
    ]);

    if let Some(bsd_name) = plist_string(dict, "BSD Name") {
        let next = IoRegistryIdentity {
            device_serial: current_device_serial.clone(),
            media_uuid: plist_string(dict, "UUID"),
            device_guid: plist_data_or_string(dict, "DeviceGUID"),
        };
        let entry = identities.entry(bsd_name).or_default();
        merge_io_registry_identity(entry, &next);
    }

    for child in plist_children(dict) {
        collect_io_registry_identities(child, current_device_serial.clone(), identities);
    }
}

fn load_io_registry_identities() -> HashMap<String, IoRegistryIdentity> {
    let mut identities = HashMap::new();
    let Some(value) = load_ioreg_plist(&["-a", "-r", "-c", "IOBlockStorageDevice", "-l"]) else {
        return identities;
    };

    if let Some(items) = value.as_array() {
        for item in items {
            collect_io_registry_identities(item, None, &mut identities);
        }
    }

    identities
}

fn merge_usb_mass_storage_identity(
    current: &mut UsbMassStorageIdentity,
    next: &UsbMassStorageIdentity,
) {
    current.device_serial = current
        .device_serial
        .clone()
        .or_else(|| next.device_serial.clone());
    current.transport_serial = current
        .transport_serial
        .clone()
        .or_else(|| next.transport_serial.clone());
}

fn collect_usb_mass_storage_identities(
    node: &plist::Value,
    inherited_device_serial: Option<String>,
    inherited_transport_serial: Option<String>,
    identities: &mut HashMap<String, UsbMassStorageIdentity>,
) {
    let Some(dict) = node.as_dictionary() else {
        return;
    };

    let current_device_serial = first_non_empty([
        inherited_device_serial,
        plist_nested_string(dict, &["Device Characteristics", "Serial Number"]),
        plist_nested_string(dict, &["Metadata", "Serial Number"]),
        plist_string(dict, "INQUIRY Unit Serial Number"),
        plist_string(dict, "Serial Number"),
    ]);
    let current_transport_serial = first_non_empty([
        inherited_transport_serial,
        plist_string(dict, "USB Serial Number"),
        plist_string(dict, "kUSBSerialNumberString"),
        plist_nested_string(dict, &["USB Device Info", "USB Serial Number"]),
        plist_nested_string(dict, &["USB Device Info", "kUSBSerialNumberString"]),
        plist_nested_string(dict, &["Metadata", "Serial Number"]),
    ]);

    if let Some(bsd_name) = plist_string(dict, "BSD Name") {
        let next = UsbMassStorageIdentity {
            device_serial: current_device_serial.clone(),
            transport_serial: current_transport_serial.clone(),
        };
        let entry = identities.entry(bsd_name).or_default();
        merge_usb_mass_storage_identity(entry, &next);
    }

    for child in plist_children(dict) {
        collect_usb_mass_storage_identities(
            child,
            current_device_serial.clone(),
            current_transport_serial.clone(),
            identities,
        );
    }
}

fn load_usb_mass_storage_identities() -> HashMap<String, UsbMassStorageIdentity> {
    let mut identities = HashMap::new();
    let Some(value) = load_ioreg_plist(&["-a", "-r", "-c", "IOUSBMassStorageDriverNub", "-l"])
    else {
        return identities;
    };

    if let Some(items) = value.as_array() {
        for item in items {
            collect_usb_mass_storage_identities(item, None, None, &mut identities);
        }
    }

    identities
}

/// plist 값이 정수 또는 문자열일 때 문자열로 정규화한다.
fn plist_int_or_string(dict: &plist::Dictionary, key: &str) -> Option<String> {
    let value = dict.get(key)?;
    if let Some(unsigned) = value.as_unsigned_integer() {
        return Some(unsigned.to_string());
    }
    if let Some(signed) = value.as_signed_integer() {
        return Some(signed.to_string());
    }
    normalize_optional_string(value.as_string().map(|value| value.to_string()))
}

/// SD 카드 CID 필드(Manufacturer ID, Product Name, Serial Number)로 "MID:PNM:PSN"을 만든다.
/// 세 값이 모두 있어야 식별자로 인정한다.
fn sd_card_cid_from_dict(dict: &plist::Dictionary) -> Option<String> {
    let manufacturer_id = plist_int_or_string(dict, "Manufacturer ID")?;
    let product_name = plist_int_or_string(dict, "Product Name")?;
    let serial_number = plist_int_or_string(dict, "Serial Number")?;
    // 소스 토큰("[SD_CARD_CID:...]")을 깨뜨리는 문자는 식별자로 쓰지 않는다.
    if [&manufacturer_id, &product_name, &serial_number]
        .iter()
        .any(|part| part.contains(']') || part.contains('['))
    {
        return None;
    }
    Some(format!("{manufacturer_id}:{product_name}:{serial_number}"))
}

fn sd_card_cid_from_node(dict: &plist::Dictionary) -> Option<String> {
    ["Card Characteristics", "Metadata"]
        .iter()
        .filter_map(|key| dict.get(key).and_then(|value| value.as_dictionary()))
        .find_map(sd_card_cid_from_dict)
}

fn collect_sd_card_cids(
    node: &plist::Value,
    inherited_cid: Option<String>,
    cids: &mut HashMap<String, String>,
) {
    let Some(dict) = node.as_dictionary() else {
        return;
    };

    // 슬롯 노드는 "Card Characteristics"를, 전송 상태 자식 노드는 "Metadata"를 노출한다.
    // 블록 스토리지 서브트리는 슬롯의 형제 자식이므로 슬롯 수준에서 CID를 결정해 내려준다.
    let current_cid = inherited_cid
        .or_else(|| sd_card_cid_from_node(dict))
        .or_else(|| {
            plist_children(dict)
                .iter()
                .filter_map(|child| child.as_dictionary())
                .find_map(sd_card_cid_from_node)
        });

    if let (Some(bsd_name), Some(cid)) = (plist_string(dict, "BSD Name"), current_cid.as_ref()) {
        cids.entry(bsd_name).or_insert_with(|| cid.clone());
    }

    for child in plist_children(dict) {
        collect_sd_card_cids(child, current_cid.clone(), cids);
    }
}

/// `ioreg -a -r -c AppleSDXCSlot -l` 출력에서 BSD 이름 → SD 카드 CID 매핑을 만든다 (순수 함수).
fn parse_sd_card_cids_from_ioreg_plist(data: &[u8]) -> HashMap<String, String> {
    let mut cids = HashMap::new();
    let Ok(value) = plist::from_bytes::<plist::Value>(data) else {
        return cids;
    };
    if let Some(items) = value.as_array() {
        for item in items {
            collect_sd_card_cids(item, None, &mut cids);
        }
    }
    cids
}

fn load_sd_card_cids() -> HashMap<String, String> {
    let Ok(output) = Command::new("ioreg")
        .args(["-a", "-r", "-c", "AppleSDXCSlot", "-l"])
        .output()
    else {
        return HashMap::new();
    };
    if !output.status.success() {
        return HashMap::new();
    }
    parse_sd_card_cids_from_ioreg_plist(&output.stdout)
}

fn enrich_volume_metadata(
    mut metadata: VolumeMetadata,
    io_registry_identities: &HashMap<String, IoRegistryIdentity>,
    usb_mass_storage_identities: &HashMap<String, UsbMassStorageIdentity>,
    sd_card_cids: &HashMap<String, String>,
) -> VolumeMetadata {
    let lookup_keys = [
        metadata.device_identifier.clone(),
        metadata.parent_whole_disk.clone(),
    ];

    for key in lookup_keys.into_iter().flatten() {
        if let Some(identity) = io_registry_identities.get(&key) {
            metadata.device_serial = metadata
                .device_serial
                .clone()
                .or_else(|| identity.device_serial.clone());
            metadata.media_uuid = metadata
                .media_uuid
                .clone()
                .or_else(|| identity.media_uuid.clone());
            metadata.device_guid = metadata
                .device_guid
                .clone()
                .or_else(|| identity.device_guid.clone());
        }

        if let Some(identity) = usb_mass_storage_identities.get(&key) {
            metadata.device_serial = metadata
                .device_serial
                .clone()
                .or_else(|| identity.device_serial.clone());
            metadata.transport_serial = metadata
                .transport_serial
                .clone()
                .or_else(|| identity.transport_serial.clone());
        }

        if metadata.sd_card_cid.is_none() {
            metadata.sd_card_cid = sd_card_cids.get(&key).cloned();
        }
    }

    metadata
}

fn c_char_buffer_to_string(buffer: &[nix::libc::c_char]) -> String {
    let bytes: Vec<u8> = buffer
        .iter()
        .take_while(|&&c| c != 0)
        .map(|&c| c as u8)
        .collect();
    String::from_utf8_lossy(&bytes).to_string()
}

fn mount_name(path: &Path) -> String {
    if path == Path::new(ROOT_MOUNT) {
        return "Macintosh HD".to_string();
    }
    path.file_name()
        .and_then(|n| n.to_str())
        .filter(|name| !name.is_empty())
        .unwrap_or("Unknown")
        .to_string()
}

fn is_user_visible_mount(path: &Path, flags: u32) -> bool {
    if path == Path::new(ROOT_MOUNT) {
        return true;
    }

    let Some(path_str) = path.to_str() else {
        return false;
    };

    if !path_str.starts_with(VOLUMES_ROOT) {
        return false;
    }

    if flags & nix::libc::MNT_DONTBROWSE as u32 != 0 {
        return false;
    }

    let volume_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_lowercase();

    if volume_name.starts_with('.') {
        return false;
    }

    if volume_name == "com.apple.timemachine.localsnapshots" {
        return false;
    }

    if path_str.contains("/.timemachine/") || path_str.ends_with("/.timemachine") {
        return false;
    }

    true
}

fn is_network_mount(flags: u32) -> bool {
    flags & nix::libc::MNT_LOCAL as u32 == 0
}

fn is_removable_mount(
    entry: &MountEntry,
    is_network: bool,
    metadata: Option<&VolumeMetadata>,
) -> bool {
    if is_network {
        return false;
    }

    let Some(path_str) = entry.mount_point.to_str() else {
        return false;
    };

    if !path_str.starts_with(VOLUMES_ROOT) {
        return false;
    }

    if !entry.mount_from.starts_with("/dev/disk") {
        return false;
    }

    let Some(metadata) = metadata else {
        return false;
    };

    let is_external_removable = metadata.internal == Some(false)
        && (metadata.ejectable == Some(true) || metadata.removable_media == Some(true));

    is_external_removable || is_built_in_sd_card(metadata)
}

/// Mac 내장 SD 카드 슬롯은 diskutil이 Internal=true로 보고하므로 별도로 허용한다.
/// 내장 디스크 오인 unmount를 막기 위해 SD 프로토콜 + RemovableMedia일 때만 인정한다.
fn is_built_in_sd_card(metadata: &VolumeMetadata) -> bool {
    metadata.removable_media == Some(true)
        && metadata
            .bus_protocol
            .as_deref()
            .is_some_and(|protocol| protocol.eq_ignore_ascii_case("Secure Digital"))
}

fn find_matching_removable_mount_root(
    path: &Path,
    removable_volumes: &[VolumeInfo],
) -> Option<PathBuf> {
    removable_volumes
        .iter()
        .filter_map(|volume| {
            let mount_point = &volume.mount_point;
            if path == mount_point || path.starts_with(mount_point) {
                Some(mount_point.clone())
            } else {
                None
            }
        })
        .max_by_key(|mount_point| mount_point.components().count())
}

fn volume_info_from_mount(
    entry: &MountEntry,
    is_network: bool,
    is_removable: bool,
    metadata: VolumeMetadata,
) -> VolumeInfo {
    let (total_bytes, available_bytes) = if is_network {
        (None, None)
    } else {
        (
            Some(entry.blocks.saturating_mul(entry.block_size)),
            Some(entry.blocks_available.saturating_mul(entry.block_size)),
        )
    };

    VolumeInfo {
        name: mount_name(&entry.mount_point),
        path: entry.mount_point.clone(),
        mount_point: entry.mount_point.clone(),
        total_bytes,
        available_bytes,
        is_network,
        is_removable,
        volume_uuid: metadata.volume_uuid,
        disk_uuid: metadata.disk_uuid,
        device_serial: metadata.device_serial,
        media_uuid: metadata.media_uuid,
        device_guid: metadata.device_guid,
        transport_serial: metadata.transport_serial,
        bus_protocol: metadata.bus_protocol,
        filesystem_name: metadata.filesystem_name,
        sd_card_cid: metadata.sd_card_cid,
    }
}

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn getmntinfo_r_np(
        mntbufp: *mut *mut nix::libc::statfs,
        flags: nix::libc::c_int,
    ) -> nix::libc::c_int;
}

#[cfg(target_os = "macos")]
fn list_mount_entries() -> Result<Vec<MountEntry>> {
    let mut mount_buf: *mut nix::libc::statfs = std::ptr::null_mut();
    let count = unsafe {
        // SAFETY: getmntinfo_r_np writes a pointer to an allocated statfs array on success.
        getmntinfo_r_np(&mut mount_buf, nix::libc::MNT_NOWAIT)
    };

    if count <= 0 || mount_buf.is_null() {
        return Err(anyhow::anyhow!(
            "Failed to list mounted filesystems: {}",
            std::io::Error::last_os_error()
        ));
    }

    let mount_slice = unsafe {
        // SAFETY: count and pointer are returned by getmntinfo_r_np above.
        std::slice::from_raw_parts(mount_buf, count as usize)
    };

    let mut entries = Vec::with_capacity(count as usize);
    for stat in mount_slice {
        let mount_point = PathBuf::from(c_char_buffer_to_string(&stat.f_mntonname));
        if mount_point.as_os_str().is_empty() {
            continue;
        }

        entries.push(MountEntry {
            mount_point,
            mount_from: c_char_buffer_to_string(&stat.f_mntfromname),
            flags: stat.f_flags,
            block_size: stat.f_bsize as u64,
            blocks: stat.f_blocks,
            blocks_available: stat.f_bavail,
        });
    }

    unsafe {
        // SAFETY: getmntinfo_r_np allocates this buffer and requires the caller to free it.
        nix::libc::free(mount_buf.cast());
    }

    Ok(entries)
}

#[cfg(not(target_os = "macos"))]
fn list_mount_entries() -> Result<Vec<MountEntry>> {
    Err(anyhow::anyhow!(
        "list_mount_entries is only supported on macOS"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_list_volumes() {
        let monitor = DiskMonitor::new();
        let volumes = monitor.list_volumes();
        assert!(volumes.is_ok());
    }

    #[test]
    fn test_folder_watcher_creation() {
        let temp = tempfile::tempdir().unwrap();
        let _watcher = FolderWatcher::new(temp.path().to_path_buf(), |_| {});
    }

    #[test]
    fn test_parse_volume_metadata() {
        // Mock output of `diskutil info -plist`
        // Based on user provided example (though user provided `list -plist`, the structure keys are consistent)
        let xml = r#"
        <?xml version="1.0" encoding="UTF-8"?>
        <!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
        <plist version="1.0">
        <dict>
            <key>VolumeName</key>
            <string>TestVolume</string>
            <key>VolumeUUID</key>
            <string>D47B2E09-AF70-3B66-B96F-D51909930EEA</string>
            <key>DiskPartitionUUID</key>
            <string>F7E6416E-BAD0-4304-8B13-E3268A1A1A07</string>
            <key>Internal</key>
            <false/>
            <key>Ejectable</key>
            <true/>
            <key>RemovableMedia</key>
            <true/>
            <key>DeviceIdentifier</key>
            <string>disk8s1</string>
        </dict>
        </plist>
        "#;

        let metadata = DiskMonitor::parse_volume_metadata_from_plist(xml.as_bytes())
            .expect("metadata should parse");
        assert_eq!(
            metadata.volume_uuid,
            Some("D47B2E09-AF70-3B66-B96F-D51909930EEA".to_string())
        );
        assert_eq!(
            metadata.disk_uuid,
            Some("F7E6416E-BAD0-4304-8B13-E3268A1A1A07".to_string())
        );
        assert_eq!(metadata.internal, Some(false));
        assert_eq!(metadata.ejectable, Some(true));
        assert_eq!(metadata.removable_media, Some(true));
    }

    #[test]
    fn test_parse_volume_metadata_missing_fields() {
        let xml = r#"
        <?xml version="1.0" encoding="UTF-8"?>
        <!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
        <plist version="1.0">
        <dict>
            <key>VolumeName</key>
            <string>NoUUID</string>
        </dict>
        </plist>
        "#;

        let metadata = DiskMonitor::parse_volume_metadata_from_plist(xml.as_bytes())
            .expect("metadata should parse");
        assert_eq!(metadata.volume_uuid, None);
        assert_eq!(metadata.disk_uuid, None);
        assert_eq!(metadata.internal, None);
        assert_eq!(metadata.ejectable, None);
        assert_eq!(metadata.removable_media, None);
    }

    #[test]
    fn test_is_user_visible_mount_filters_expected_paths() {
        let browsable_flags = 0u32;

        assert!(is_user_visible_mount(Path::new("/"), browsable_flags));
        assert!(is_user_visible_mount(
            Path::new("/Volumes/EVO990"),
            browsable_flags
        ));
        assert!(!is_user_visible_mount(
            Path::new("/System/Volumes/VM"),
            browsable_flags
        ));
        assert!(!is_user_visible_mount(
            Path::new("/Volumes/.timemachine"),
            browsable_flags
        ));
        assert!(!is_user_visible_mount(
            Path::new("/Volumes/.timemachine/backup"),
            browsable_flags
        ));
        assert!(!is_user_visible_mount(
            Path::new("/Volumes/com.apple.TimeMachine.localsnapshots"),
            browsable_flags
        ));
        assert!(!is_user_visible_mount(
            Path::new("/Volumes/Visible"),
            nix::libc::MNT_DONTBROWSE as u32
        ));
    }

    #[test]
    fn test_local_mount_preserves_capacity_and_identity_metadata() {
        let entry = MountEntry {
            mount_point: PathBuf::from("/Volumes/CARD"),
            mount_from: "/dev/disk8s1".to_string(),
            flags: nix::libc::MNT_LOCAL as u32,
            block_size: 4096,
            blocks: 100,
            blocks_available: 40,
        };
        let metadata = VolumeMetadata {
            volume_uuid: Some("volume-uuid".to_string()),
            disk_uuid: Some("disk-uuid".to_string()),
            device_serial: Some("device-serial".to_string()),
            media_uuid: Some("media-uuid".to_string()),
            device_guid: Some("device-guid".to_string()),
            transport_serial: Some("transport-serial".to_string()),
            bus_protocol: Some("USB".to_string()),
            filesystem_name: Some("ExFAT".to_string()),
            sd_card_cid: Some("MID:PNM:PSN".to_string()),
            ..VolumeMetadata::default()
        };
        let volume = volume_info_from_mount(&entry, false, true, metadata.clone());
        assert_eq!(volume.path, entry.mount_point);
        assert_eq!(volume.mount_point, entry.mount_point);
        assert_eq!(volume.name, "CARD");
        assert_eq!(volume.total_bytes, Some(409600));
        assert_eq!(volume.available_bytes, Some(163840));
        assert!(!volume.is_network);
        assert!(volume.is_removable);
        assert_eq!(volume.volume_uuid, metadata.volume_uuid);
        assert_eq!(volume.disk_uuid, metadata.disk_uuid);
        assert_eq!(volume.device_serial, metadata.device_serial);
        assert_eq!(volume.media_uuid, metadata.media_uuid);
        assert_eq!(volume.device_guid, metadata.device_guid);
        assert_eq!(volume.transport_serial, metadata.transport_serial);
        assert_eq!(volume.bus_protocol, metadata.bus_protocol);
        assert_eq!(volume.filesystem_name, metadata.filesystem_name);
        assert_eq!(volume.sd_card_cid, metadata.sd_card_cid);
    }

    #[test]
    fn test_network_mount_capacity_is_none() {
        let entry = MountEntry {
            mount_point: PathBuf::from("/Volumes/NAS"),
            mount_from: "//nas.local/share".to_string(),
            flags: 0, // MNT_LOCAL 미포함 = 네트워크 마운트
            block_size: 4096,
            blocks: 100,
            blocks_available: 40,
        };

        let volume = volume_info_from_mount(&entry, true, false, VolumeMetadata::default());

        assert!(volume.is_network);
        assert_eq!(volume.total_bytes, None);
        assert_eq!(volume.available_bytes, None);
        assert!(!volume.is_removable);
    }

    #[test]
    fn test_is_removable_mount_requires_external_metadata() {
        let entry = MountEntry {
            mount_point: PathBuf::from("/Volumes/USB"),
            mount_from: "/dev/disk8s1".to_string(),
            flags: nix::libc::MNT_LOCAL as u32,
            block_size: 4096,
            blocks: 100,
            blocks_available: 40,
        };

        let removable_by_ejectable = VolumeMetadata {
            internal: Some(false),
            ejectable: Some(true),
            removable_media: Some(false),
            ..VolumeMetadata::default()
        };
        assert!(is_removable_mount(
            &entry,
            false,
            Some(&removable_by_ejectable)
        ));

        let removable_by_media_flag = VolumeMetadata {
            internal: Some(false),
            ejectable: Some(false),
            removable_media: Some(true),
            ..VolumeMetadata::default()
        };
        assert!(is_removable_mount(
            &entry,
            false,
            Some(&removable_by_media_flag)
        ));

        let internal_volume = VolumeMetadata {
            internal: Some(true),
            ejectable: Some(true),
            removable_media: Some(true),
            ..VolumeMetadata::default()
        };
        assert!(!is_removable_mount(&entry, false, Some(&internal_volume)));
        assert!(!is_removable_mount(&entry, false, None));

        // Mac 내장 SD 카드 슬롯은 Internal=true로 보고되지만 카드 자체는 이동식이다.
        let built_in_sd_card = VolumeMetadata {
            internal: Some(true),
            ejectable: Some(true),
            removable_media: Some(true),
            bus_protocol: Some("Secure Digital".to_string()),
            ..VolumeMetadata::default()
        };
        assert!(is_removable_mount(&entry, false, Some(&built_in_sd_card)));

        let built_in_sd_without_media_flag = VolumeMetadata {
            removable_media: Some(false),
            ..built_in_sd_card.clone()
        };
        assert!(!is_removable_mount(
            &entry,
            false,
            Some(&built_in_sd_without_media_flag)
        ));

        let internal_non_sd_removable = VolumeMetadata {
            bus_protocol: Some("PCI-Express".to_string()),
            ..built_in_sd_card
        };
        assert!(!is_removable_mount(
            &entry,
            false,
            Some(&internal_non_sd_removable)
        ));
        assert!(!is_removable_mount(
            &entry,
            true,
            Some(&removable_by_ejectable)
        ));

        let non_disk_entry = MountEntry {
            mount_from: "/dev/apfs".to_string(),
            ..entry.clone()
        };
        assert!(!is_removable_mount(
            &non_disk_entry,
            false,
            Some(&removable_by_ejectable)
        ));

        let non_volumes_entry = MountEntry {
            mount_point: PathBuf::from("/Users/kimjeongjin"),
            ..entry
        };
        assert!(!is_removable_mount(
            &non_volumes_entry,
            false,
            Some(&removable_by_ejectable)
        ));
    }

    const SDXC_SLOT_FIXTURE: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<array>
    <dict>
        <key>Card Present</key>
        <true/>
        <key>Metadata</key>
        <dict/>
        <key>Card Characteristics</key>
        <dict>
            <key>Manufacturer ID</key>
            <integer>39</integer>
            <key>Product Name</key>
            <string>MTG2c</string>
            <key>Serial Number</key>
            <integer>17826466</integer>
            <key>Manufacturing Date</key>
            <string>2025-04</string>
            <key>Block Count</key>
            <integer>493125632</integer>
        </dict>
        <key>IORegistryEntryChildren</key>
        <array>
            <dict>
                <key>IOObjectClass</key>
                <string>IOPortTransportStateSD</string>
                <key>Metadata</key>
                <dict>
                    <key>Manufacturer ID</key>
                    <integer>39</integer>
                    <key>Product Name</key>
                    <string>MTG2c</string>
                    <key>Serial Number</key>
                    <integer>17826466</integer>
                </dict>
            </dict>
            <dict>
                <key>IOObjectClass</key>
                <string>AppleSDXCBlockStorageDevice</string>
                <key>IORegistryEntryChildren</key>
                <array>
                    <dict>
                        <key>IORegistryEntryChildren</key>
                        <array>
                            <dict>
                                <key>BSD Name</key>
                                <string>disk14</string>
                                <key>IORegistryEntryChildren</key>
                                <array>
                                    <dict>
                                        <key>IORegistryEntryChildren</key>
                                        <array>
                                            <dict>
                                                <key>BSD Name</key>
                                                <string>disk14s1</string>
                                            </dict>
                                        </array>
                                    </dict>
                                </array>
                            </dict>
                        </array>
                    </dict>
                </array>
            </dict>
        </array>
    </dict>
</array>
</plist>"#;

    #[test]
    fn test_parse_sd_card_cids_maps_bsd_names_to_cid() {
        let cids = parse_sd_card_cids_from_ioreg_plist(SDXC_SLOT_FIXTURE.as_bytes());
        assert_eq!(
            cids.get("disk14").map(String::as_str),
            Some("39:MTG2c:17826466")
        );
        assert_eq!(
            cids.get("disk14s1").map(String::as_str),
            Some("39:MTG2c:17826466")
        );
        assert_eq!(cids.len(), 2);
    }

    #[test]
    fn test_parse_sd_card_cids_falls_back_to_transport_metadata() {
        let xml = SDXC_SLOT_FIXTURE.replace("<key>Card Characteristics</key>", "<key>Unused</key>");
        let cids = parse_sd_card_cids_from_ioreg_plist(xml.as_bytes());
        assert_eq!(
            cids.get("disk14s1").map(String::as_str),
            Some("39:MTG2c:17826466")
        );
    }

    #[test]
    fn test_parse_sd_card_cids_requires_complete_cid() {
        let xml = SDXC_SLOT_FIXTURE.replace("<string>MTG2c</string>", "<string> </string>");
        let cids = parse_sd_card_cids_from_ioreg_plist(xml.as_bytes());
        assert!(cids.is_empty());
    }

    #[test]
    fn test_parse_sd_card_cids_handles_empty_or_invalid_output() {
        let empty = r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><array/></plist>"#;
        assert!(parse_sd_card_cids_from_ioreg_plist(empty.as_bytes()).is_empty());
        assert!(parse_sd_card_cids_from_ioreg_plist(b"").is_empty());
    }

    #[test]
    fn test_enrich_volume_metadata_applies_sd_card_cid_from_parent_disk() {
        let metadata = VolumeMetadata {
            device_identifier: Some("disk14s1".to_string()),
            parent_whole_disk: Some("disk14".to_string()),
            ..Default::default()
        };
        let mut sd_card_cids = HashMap::new();
        sd_card_cids.insert("disk14".to_string(), "39:MTG2c:17826466".to_string());

        let enriched =
            enrich_volume_metadata(metadata, &HashMap::new(), &HashMap::new(), &sd_card_cids);
        assert_eq!(enriched.sd_card_cid.as_deref(), Some("39:MTG2c:17826466"));
    }

    #[test]
    fn test_find_matching_removable_mount_root() {
        let removable_volumes = vec![
            VolumeInfo {
                name: "USB".to_string(),
                path: PathBuf::from("/Volumes/USB"),
                mount_point: PathBuf::from("/Volumes/USB"),
                total_bytes: None,
                available_bytes: None,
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
            },
            VolumeInfo {
                name: "USB-NESTED".to_string(),
                path: PathBuf::from("/Volumes/USB/DCIM"),
                mount_point: PathBuf::from("/Volumes/USB/DCIM"),
                total_bytes: None,
                available_bytes: None,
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
            },
        ];

        let matched = find_matching_removable_mount_root(
            Path::new("/Volumes/USB/DCIM/100MSDCF"),
            &removable_volumes,
        );
        assert_eq!(matched, Some(PathBuf::from("/Volumes/USB/DCIM")));

        let matched_root =
            find_matching_removable_mount_root(Path::new("/Volumes/USB"), &removable_volumes);
        assert_eq!(matched_root, Some(PathBuf::from("/Volumes/USB")));

        let unmatched = find_matching_removable_mount_root(
            Path::new("/Volumes/INTERNAL/Documents"),
            &removable_volumes,
        );
        assert_eq!(unmatched, None);
    }
}
