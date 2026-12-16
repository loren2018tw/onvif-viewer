use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FFmpegStatus {
    pub installed: bool,
    pub install_command: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreviewSession {
    pub session_id: String,
    pub preview_url: String,
    pub stream_uri: String,
    pub has_audio: Option<bool>,
    pub video_codec: Option<String>,
    pub audio_included: bool,
    pub reused: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CameraInfo {
    pub id: String,
    pub name: String,
    pub address: String,
    pub onvif_port: u16,
    pub username: String,
    pub password: String,
    pub stream_uri: Option<String>,
    pub manufacturer: Option<String>,
    pub model: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveredCamera {
    pub address: String,
    pub port: u16,
    pub name: Option<String>,
    pub manufacturer: Option<String>,
    pub model: Option<String>,
    pub xaddrs: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanRange {
    pub start_ip: String,
    pub end_ip: String,
    pub port: u16,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[allow(dead_code)]
pub struct StreamInfo {
    pub uri: String,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RestoreMode {
    Merge,
    Overwrite,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupResult {
    pub file_path: String,
    pub count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RestorePreview {
    pub file_path: String,
    pub exported_at: Option<DateTime<Utc>>,
    pub is_legacy_format: bool,
    pub backup_count: usize,
    pub current_count: usize,
    pub merge_added: usize,
    pub merge_updated: usize,
    pub merge_kept: usize,
    pub overwrite_removed: usize,
    pub overwrite_loaded: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RestoreResult {
    pub cameras: Vec<CameraInfo>,
    pub mode: RestoreMode,
    pub added: usize,
    pub updated: usize,
    pub removed: usize,
    pub total: usize,
}
