use crate::models::{CameraInfo, RestoreMode, RestorePreview, RestoreResult};
use anyhow::{bail, Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use uuid::Uuid;

pub const BACKUP_FORMAT_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CameraBackupFile {
    version: u32,
    exported_at: DateTime<Utc>,
    cameras: Vec<CameraInfo>,
}

#[derive(Debug, Clone)]
pub struct ParsedBackup {
    pub exported_at: Option<DateTime<Utc>>,
    pub is_legacy_format: bool,
    pub cameras: Vec<CameraInfo>,
}

#[derive(Debug, Deserialize)]
struct RawCameraEntry {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    address: Option<String>,
    #[serde(default)]
    onvif_port: Option<u16>,
    #[serde(default)]
    username: Option<String>,
    #[serde(default)]
    password: Option<String>,
    #[serde(default)]
    stream_uri: Option<String>,
    #[serde(default)]
    manufacturer: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    created_at: Option<DateTime<Utc>>,
    #[serde(default)]
    updated_at: Option<DateTime<Utc>>,
}

fn storage_path() -> Result<PathBuf> {
    let config_dir = dirs::config_dir().context("Failed to find config directory")?;
    let app_dir = config_dir.join("onvif-viewer");
    std::fs::create_dir_all(&app_dir).context("Failed to create config directory")?;
    Ok(app_dir.join("cameras.json"))
}

/// 透過同目錄暫存檔加上 rename 進行原子寫入，避免寫入中斷導致原檔案損毀。
fn write_file_atomic(path: &Path, content: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("無法建立目標目錄：{}", parent.display()))?;
        }
    }

    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("cameras.json");
    let tmp_name = format!(".{file_name}.tmp-{}", Uuid::new_v4());
    let tmp_path = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(tmp_name),
        _ => PathBuf::from(tmp_name),
    };

    if let Err(err) = std::fs::write(&tmp_path, content) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(err).with_context(|| format!("無法寫入暫存檔：{}", tmp_path.display()));
    }

    if let Err(err) = std::fs::rename(&tmp_path, path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(err).with_context(|| format!("無法取代目標檔案：{}", path.display()));
    }

    Ok(())
}

/// 依 IPv4 數值排序，同 IP 再依連接埠升冪；無法解析為 IPv4 的位址排在最後。
fn sort_cameras(cameras: &mut [CameraInfo]) {
    cameras.sort_by(|a, b| {
        match (
            a.address.parse::<Ipv4Addr>(),
            b.address.parse::<Ipv4Addr>(),
        ) {
            (Ok(a_ip), Ok(b_ip)) => a_ip
                .cmp(&b_ip)
                .then_with(|| a.onvif_port.cmp(&b.onvif_port)),
            (Ok(_), Err(_)) => Ordering::Less,
            (Err(_), Ok(_)) => Ordering::Greater,
            (Err(_), Err(_)) => a
                .address
                .to_lowercase()
                .cmp(&b.address.to_lowercase())
                .then_with(|| a.onvif_port.cmp(&b.onvif_port)),
        }
    });
}

pub fn load_cameras() -> Result<Vec<CameraInfo>> {
    let path = storage_path()?;
    if !path.exists() {
        return Ok(Vec::new());
    }
    let content = std::fs::read_to_string(&path).context("Failed to read cameras file")?;
    let mut cameras: Vec<CameraInfo> =
        serde_json::from_str(&content).context("Failed to parse cameras file")?;
    sort_cameras(&mut cameras);
    Ok(cameras)
}

pub fn save_cameras(cameras: &[CameraInfo]) -> Result<()> {
    let path = storage_path()?;
    let content = serde_json::to_string_pretty(cameras).context("Failed to serialize cameras")?;
    write_file_atomic(&path, &content).context("Failed to write cameras file")?;
    Ok(())
}

pub fn export_backup_to_path(path: &Path, cameras: &[CameraInfo]) -> Result<()> {
    let backup = CameraBackupFile {
        version: BACKUP_FORMAT_VERSION,
        exported_at: Utc::now(),
        cameras: cameras.to_vec(),
    };
    let content = serde_json::to_string_pretty(&backup).context("攝影機備份資料序列化失敗")?;
    write_file_atomic(path, &content)?;
    Ok(())
}

fn validate_and_normalize_entry(value: serde_json::Value, index: usize) -> Result<CameraInfo> {
    let row = index + 1;
    let raw: RawCameraEntry = serde_json::from_value(value)
        .with_context(|| format!("第 {row} 筆攝影機資料格式錯誤"))?;

    let address = raw
        .address
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .with_context(|| format!("第 {row} 筆攝影機缺少有效的位址（address）"))?;

    let onvif_port = raw
        .onvif_port
        .filter(|&port| port > 0)
        .with_context(|| format!("第 {row} 筆攝影機的 ONVIF 連接埠無效（必須為 1～65535）"))?;

    let name = raw
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| address.clone());

    let id = raw
        .id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| Uuid::new_v4().to_string());

    let now = Utc::now();
    let created_at = raw.created_at.unwrap_or(now);
    let updated_at = raw.updated_at.unwrap_or(created_at);

    Ok(CameraInfo {
        id,
        name,
        address,
        onvif_port,
        username: raw.username.unwrap_or_default(),
        password: raw.password.unwrap_or_default(),
        stream_uri: raw.stream_uri,
        manufacturer: raw.manufacturer,
        model: raw.model,
        created_at,
        updated_at,
    })
}

/// 備份檔內部若出現重複的 (address, onvif_port)，以最後一筆為準；不同位址若 id 衝突則重產 UUID。
fn dedup_cameras_last_wins(cameras: Vec<CameraInfo>) -> Vec<CameraInfo> {
    let mut seen_keys = HashSet::new();
    let mut rev_deduped = Vec::with_capacity(cameras.len());

    for cam in cameras.into_iter().rev() {
        let key = (cam.address.clone(), cam.onvif_port);
        if seen_keys.insert(key) {
            rev_deduped.push(cam);
        }
    }
    rev_deduped.reverse();

    let mut used_ids = HashSet::new();
    for cam in &mut rev_deduped {
        if !used_ids.insert(cam.id.clone()) {
            let mut next_id = Uuid::new_v4().to_string();
            while !used_ids.insert(next_id.clone()) {
                next_id = Uuid::new_v4().to_string();
            }
            cam.id = next_id;
        }
    }

    rev_deduped
}

pub fn parse_backup_str(content: &str) -> Result<ParsedBackup> {
    let root: serde_json::Value =
        serde_json::from_str(content).context("備份檔不是有效的 JSON 格式")?;

    let (exported_at, is_legacy_format, items) = match root {
        serde_json::Value::Array(items) => (None, true, items),
        serde_json::Value::Object(mut map) => {
            let version_val = map
                .remove("version")
                .context("備份檔缺少 version 欄位")?;
            let version = version_val
                .as_u64()
                .filter(|&v| v >= 1)
                .context("備份檔的 version 格式無效")?;
            if version > u64::from(BACKUP_FORMAT_VERSION) {
                bail!(
                    "不支援的備份檔版本（v{version}），目前最高支援 v{BACKUP_FORMAT_VERSION}"
                );
            }

            let exported_at = match map.remove("exported_at") {
                Some(serde_json::Value::Null) | None => None,
                Some(val) => Some(
                    serde_json::from_value::<DateTime<Utc>>(val)
                        .context("備份檔的 exported_at 時間格式無效")?,
                ),
            };

            let cameras_val = map
                .remove("cameras")
                .context("備份檔缺少 cameras 欄位")?;
            let items = match cameras_val {
                serde_json::Value::Array(items) => items,
                _ => bail!("備份檔的 cameras 欄位必須是陣列"),
            };

            (exported_at, false, items)
        }
        _ => bail!("備份檔格式無效：最外層必須是物件或陣列"),
    };

    let mut parsed_cameras = Vec::with_capacity(items.len());
    for (idx, item) in items.into_iter().enumerate() {
        parsed_cameras.push(validate_and_normalize_entry(item, idx)?);
    }

    let cameras = dedup_cameras_last_wins(parsed_cameras);

    Ok(ParsedBackup {
        exported_at,
        is_legacy_format,
        cameras,
    })
}

pub fn read_and_parse_backup(path: &Path) -> Result<ParsedBackup> {
    let content = std::fs::read_to_string(path)
        .with_context(|| format!("無法讀取備份檔：{}", path.display()))?;
    parse_backup_str(&content)
}

pub fn compute_restore_preview(
    current: &[CameraInfo],
    parsed: &ParsedBackup,
    file_path: String,
) -> RestorePreview {
    let existing_keys: HashSet<(&str, u16)> = current
        .iter()
        .map(|c| (c.address.as_str(), c.onvif_port))
        .collect();

    let backup_count = parsed.cameras.len();
    let current_count = current.len();
    let merge_updated = parsed
        .cameras
        .iter()
        .filter(|c| existing_keys.contains(&(c.address.as_str(), c.onvif_port)))
        .count();
    let merge_added = backup_count.saturating_sub(merge_updated);
    let merge_kept = current_count.saturating_sub(merge_updated);

    RestorePreview {
        file_path,
        exported_at: parsed.exported_at,
        is_legacy_format: parsed.is_legacy_format,
        backup_count,
        current_count,
        merge_added,
        merge_updated,
        merge_kept,
        overwrite_removed: current_count,
        overwrite_loaded: backup_count,
    }
}

pub fn apply_restore_cameras(
    current: &[CameraInfo],
    backup_cameras: &[CameraInfo],
    mode: RestoreMode,
) -> (Vec<CameraInfo>, usize, usize, usize) {
    match mode {
        RestoreMode::Overwrite => {
            let mut result = dedup_cameras_last_wins(backup_cameras.to_vec());
            sort_cameras(&mut result);
            let added = result.len();
            let removed = current.len();
            (result, added, 0, removed)
        }
        RestoreMode::Merge => {
            let mut result = current.to_vec();
            let mut index_by_key: HashMap<(String, u16), usize> = result
                .iter()
                .enumerate()
                .map(|(i, c)| ((c.address.clone(), c.onvif_port), i))
                .collect();
            let mut used_ids: HashSet<String> = result.iter().map(|c| c.id.clone()).collect();

            let mut added = 0;
            let mut updated = 0;
            let now = Utc::now();

            for incoming in backup_cameras {
                let key = (incoming.address.clone(), incoming.onvif_port);
                if let Some(&idx) = index_by_key.get(&key) {
                    let existing_id = result[idx].id.clone();
                    let mut replacement = incoming.clone();
                    replacement.id = existing_id;
                    replacement.updated_at = now;
                    result[idx] = replacement;
                    updated += 1;
                } else {
                    let mut entry = incoming.clone();
                    if !used_ids.insert(entry.id.clone()) {
                        let mut next_id = Uuid::new_v4().to_string();
                        while !used_ids.insert(next_id.clone()) {
                            next_id = Uuid::new_v4().to_string();
                        }
                        entry.id = next_id;
                    }
                    let new_idx = result.len();
                    index_by_key.insert(key, new_idx);
                    result.push(entry);
                    added += 1;
                }
            }

            sort_cameras(&mut result);
            (result, added, updated, 0)
        }
    }
}

pub fn restore_cameras_from_path(path: &Path, mode: RestoreMode) -> Result<RestoreResult> {
    let parsed = read_and_parse_backup(path)?;
    let current = load_cameras()?;
    let (cameras, added, updated, removed) =
        apply_restore_cameras(&current, &parsed.cameras, mode);
    save_cameras(&cameras)?;
    let total = cameras.len();
    Ok(RestoreResult {
        cameras,
        mode,
        added,
        updated,
        removed,
        total,
    })
}

pub fn add_camera(camera: CameraInfo) -> Result<Vec<CameraInfo>> {
    let mut cameras = load_cameras()?;
    // Check for duplicate by address+port
    cameras.retain(|c| !(c.address == camera.address && c.onvif_port == camera.onvif_port));
    cameras.push(camera);
    sort_cameras(&mut cameras);
    save_cameras(&cameras)?;
    Ok(cameras)
}

pub fn remove_camera(id: &str) -> Result<Vec<CameraInfo>> {
    let mut cameras = load_cameras()?;
    cameras.retain(|c| c.id != id);
    save_cameras(&cameras)?;
    Ok(cameras)
}

pub fn update_camera(camera: CameraInfo) -> Result<Vec<CameraInfo>> {
    let mut cameras = load_cameras()?;
    if let Some(existing) = cameras.iter_mut().find(|c| c.id == camera.id) {
        *existing = camera;
    }
    sort_cameras(&mut cameras);
    save_cameras(&cameras)?;
    Ok(cameras)
}

#[cfg(test)]
mod tests {
    use super::{
        apply_restore_cameras, compute_restore_preview, export_backup_to_path, parse_backup_str,
        read_and_parse_backup, sort_cameras, write_file_atomic,
    };
    use crate::models::{CameraInfo, RestoreMode};
    use chrono::Utc;
    use uuid::Uuid;

    fn camera(name: &str, address: &str, port: u16) -> CameraInfo {
        CameraInfo {
            id: format!("{address}:{port}"),
            name: name.to_string(),
            address: address.to_string(),
            onvif_port: port,
            username: "admin".to_string(),
            password: "secret".to_string(),
            stream_uri: None,
            manufacturer: None,
            model: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    #[test]
    fn sorts_by_numeric_ipv4_then_port() {
        // 名稱刻意與 IP 順序相反，確保排序鍵是 address 而不是 name。
        let mut cameras = vec![
            camera("Z 前門", "10.1.6.100", 80),
            camera("A 後院", "10.1.6.99", 80),
            camera("M 車庫", "10.1.6.9", 80),
            camera("B 頂樓", "10.1.6.10", 80),
            camera("C 一樓", "10.1.6.1", 8000),
            camera("D 二樓", "10.1.6.1", 80),
            camera("E 主機", "camera.local", 80),
        ];

        sort_cameras(&mut cameras);

        let order: Vec<String> = cameras
            .iter()
            .map(|c| format!("{}:{}", c.address, c.onvif_port))
            .collect();
        assert_eq!(
            order,
            vec![
                "10.1.6.1:80",
                "10.1.6.1:8000",
                "10.1.6.9:80",
                "10.1.6.10:80",
                "10.1.6.99:80",
                "10.1.6.100:80",
                "camera.local:80",
            ]
        );
    }

    #[test]
    fn export_and_parse_v1_backup_round_trip() {
        let dir = std::env::temp_dir().join(format!("onvif-backup-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file_path = dir.join("backup.json");

        let list = vec![
            camera("前門", "192.168.1.10", 80),
            camera("後門", "192.168.1.11", 8080),
        ];
        export_backup_to_path(&file_path, &list).unwrap();

        let parsed = read_and_parse_backup(&file_path).unwrap();
        assert!(!parsed.is_legacy_format);
        assert!(parsed.exported_at.is_some());
        assert_eq!(parsed.cameras.len(), 2);
        assert_eq!(parsed.cameras[0].password, "secret");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_supports_legacy_array_and_fills_missing_metadata() {
        let legacy_json = r#"[
            {
                "address": " 10.0.0.5 ",
                "onvif_port": 8000,
                "username": "cam",
                "password": "pw"
            }
        ]"#;

        let parsed = parse_backup_str(legacy_json).unwrap();
        assert!(parsed.is_legacy_format);
        assert!(parsed.exported_at.is_none());
        assert_eq!(parsed.cameras.len(), 1);
        assert_eq!(parsed.cameras[0].address, "10.0.0.5");
        assert_eq!(parsed.cameras[0].name, "10.0.0.5");
        assert!(!parsed.cameras[0].id.is_empty());
    }

    #[test]
    fn parse_rejects_invalid_json_unsupported_version_and_invalid_entries() {
        assert!(parse_backup_str("{not json").is_err());
        assert!(parse_backup_str(r#"{"version": 2, "cameras": []}"#).is_err());
        assert!(parse_backup_str(
            r#"{"version": 1, "cameras": [{"address": "10.0.0.1", "onvif_port": 80}, {"address": "  ", "onvif_port": 80}]}"#
        )
        .is_err());
        assert!(parse_backup_str(
            r#"{"version": 1, "cameras": [{"address": "10.0.0.1", "onvif_port": 0}]}"#
        )
        .is_err());
    }

    #[test]
    fn parse_dedups_duplicate_address_port_keeping_last() {
        let json = r#"{
            "version": 1,
            "cameras": [
                { "id": "id-1", "name": "舊名", "address": "10.0.0.2", "onvif_port": 80, "username": "u1", "password": "p1" },
                { "id": "id-2", "name": "新名", "address": "10.0.0.2", "onvif_port": 80, "username": "u2", "password": "p2" }
            ]
        }"#;

        let parsed = parse_backup_str(json).unwrap();
        assert_eq!(parsed.cameras.len(), 1);
        assert_eq!(parsed.cameras[0].name, "新名");
        assert_eq!(parsed.cameras[0].password, "p2");
    }

    #[test]
    fn merge_preserves_existing_id_regenerates_colliding_id_and_sorts() {
        let mut current_a = camera("原本A", "10.0.0.20", 80);
        current_a.id = "local-a".to_string();
        let mut current_b = camera("原本B", "10.0.0.10", 80);
        current_b.id = "shared-id".to_string();
        let current = vec![current_a, current_b];

        let mut incoming_update = camera("更新後A", "10.0.0.20", 80);
        incoming_update.id = "backup-a".to_string();
        incoming_update.password = "new-pw".to_string();

        // 與 current_b 不同位址但同 id，合併時應自動重產新 id。
        let mut incoming_new = camera("新增C", "10.0.0.2", 80);
        incoming_new.id = "shared-id".to_string();

        let parsed = super::ParsedBackup {
            exported_at: Some(Utc::now()),
            is_legacy_format: false,
            cameras: vec![incoming_update, incoming_new],
        };
        let preview = compute_restore_preview(&current, &parsed, "test.json".to_string());
        assert_eq!(preview.merge_added, 1);
        assert_eq!(preview.merge_updated, 1);
        assert_eq!(preview.merge_kept, 1);
        assert_eq!(preview.overwrite_removed, 2);
        assert_eq!(preview.overwrite_loaded, 2);

        let (merged, added, updated, removed) =
            apply_restore_cameras(&current, &parsed.cameras, RestoreMode::Merge);
        assert_eq!((added, updated, removed), (1, 1, 0));
        assert_eq!(merged.len(), 3);
        // 依 IPv4 排序：10.0.0.2 -> 10.0.0.10 -> 10.0.0.20
        assert_eq!(merged[0].address, "10.0.0.2");
        assert_ne!(merged[0].id, "shared-id");
        assert_eq!(merged[1].address, "10.0.0.10");
        assert_eq!(merged[1].id, "shared-id");
        assert_eq!(merged[2].address, "10.0.0.20");
        assert_eq!(merged[2].id, "local-a");
        assert_eq!(merged[2].name, "更新後A");
        assert_eq!(merged[2].password, "new-pw");
    }

    #[test]
    fn overwrite_replaces_list_including_empty_backup() {
        let current = vec![camera("A", "10.0.0.1", 80), camera("B", "10.0.0.2", 80)];
        let (replaced, added, updated, removed) =
            apply_restore_cameras(&current, &[], RestoreMode::Overwrite);
        assert!(replaced.is_empty());
        assert_eq!((added, updated, removed), (0, 0, 2));
    }

    #[test]
    fn write_file_atomic_replaces_existing_file_without_leaving_temp_files() {
        let dir = std::env::temp_dir().join(format!("onvif-atomic-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("cameras.json");

        write_file_atomic(&target, "first").unwrap();
        write_file_atomic(&target, "second").unwrap();

        assert_eq!(std::fs::read_to_string(&target).unwrap(), "second");
        let entries: Vec<_> = std::fs::read_dir(&dir).unwrap().collect();
        assert_eq!(entries.len(), 1);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
