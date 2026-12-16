use crate::models::{
    BackupResult, CameraInfo, DiscoveredCamera, FFmpegStatus, PreviewSession, RestoreMode,
    RestorePreview, RestoreResult, ScanRange,
};
use crate::stream::{StreamKey, StreamPool, StreamRequest};
use chrono::Utc;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tauri_plugin_dialog::DialogExt;
use uuid::Uuid;

const PREVIEW_SUPERSEDED: &str = "預覽請求已被較新的操作取代";

/// Tracks the newest preview request so queued requests for cameras that the
/// user has already switched away from do not start another ffmpeg pipeline.
#[derive(Default)]
pub struct PreviewCancellation {
    generation: AtomicU64,
}

impl PreviewCancellation {
    fn next_generation(&self) -> u64 {
        self.generation.fetch_add(1, Ordering::SeqCst) + 1
    }

    fn cancel(&self) -> u64 {
        self.generation.fetch_add(1, Ordering::SeqCst) + 1
    }

    fn is_current(&self, generation: u64) -> bool {
        self.generation.load(Ordering::SeqCst) == generation
    }
}

fn is_rtsp_uri(uri: &str) -> bool {
    uri.starts_with("rtsp://") || uri.starts_with("rtsps://")
}

#[cfg(test)]
mod tests {
    use super::PreviewCancellation;

    #[test]
    fn newest_generation_wins() {
        let cancellation = PreviewCancellation::default();
        let first = cancellation.next_generation();
        assert!(cancellation.is_current(first));

        let second = cancellation.next_generation();
        assert!(!cancellation.is_current(first));
        assert!(cancellation.is_current(second));

        let stop_generation = cancellation.cancel();
        assert_eq!(stop_generation, 3);
        assert!(!cancellation.is_current(second));
    }
}

#[tauri::command]
pub async fn discover_onvif_cameras(
    duration_secs: Option<u64>,
) -> Result<Vec<DiscoveredCamera>, String> {
    let duration = duration_secs.unwrap_or(5);
    crate::discovery::discover_cameras(duration)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn scan_onvif_range(range: ScanRange) -> Result<Vec<DiscoveredCamera>, String> {
    crate::discovery::scan_range(&range.start_ip, &range.end_ip, range.port)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn get_stream_uri(
    address: String,
    port: u16,
    username: String,
    password: String,
    stream_type: Option<String>,
) -> Result<String, String> {
    crate::camera::get_stream_uri(
        &address,
        port,
        &username,
        &password,
        stream_type.as_deref().unwrap_or("sub"),
    )
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn test_camera_connection(
    address: String,
    port: u16,
    username: String,
    password: String,
) -> Result<(), String> {
    crate::camera::test_connection(&address, port, &username, &password)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn diagnose_camera(
    address: String,
    port: u16,
    username: String,
    password: String,
) -> Result<String, String> {
    crate::camera::diagnose_camera(&address, port, &username, &password)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn list_cameras() -> Result<Vec<CameraInfo>, String> {
    crate::storage::load_cameras().map_err(|e| e.to_string())
}

#[tauri::command]
pub fn save_camera(
    name: String,
    address: String,
    onvif_port: u16,
    username: String,
    password: String,
    stream_uri: Option<String>,
    manufacturer: Option<String>,
    model: Option<String>,
) -> Result<Vec<CameraInfo>, String> {
    let now = Utc::now();
    let camera = CameraInfo {
        id: Uuid::new_v4().to_string(),
        name,
        address,
        onvif_port,
        username,
        password,
        stream_uri,
        manufacturer,
        model,
        created_at: now,
        updated_at: now,
    };
    crate::storage::add_camera(camera).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn delete_camera(
    id: String,
    pool: tauri::State<'_, Arc<StreamPool>>,
    cancellation: tauri::State<'_, PreviewCancellation>,
) -> Result<Vec<CameraInfo>, String> {
    let cameras = crate::storage::remove_camera(&id).map_err(|e| e.to_string())?;
    // 先讓進行中的冷啟動失效，再清掉池內暖流；否則冷啟動可能在 stop_camera
    // 之後才插入，留下已刪除攝影機的串流。
    cancellation.cancel();
    pool.stop_camera(&id).await;
    Ok(cameras)
}

#[tauri::command]
pub async fn update_camera_info(
    camera: CameraInfo,
    pool: tauri::State<'_, Arc<StreamPool>>,
    cancellation: tauri::State<'_, PreviewCancellation>,
) -> Result<Vec<CameraInfo>, String> {
    let cameras = crate::storage::load_cameras().map_err(|e| e.to_string())?;
    let mut updated = camera;
    let camera_id = updated.id.clone();
    // Preserve created_at and optional fields from the existing record
    if let Some(existing) = cameras.iter().find(|c| c.id == updated.id) {
        updated.created_at = existing.created_at;
        if updated.stream_uri.is_none() {
            updated.stream_uri = existing.stream_uri.clone();
        }
        if updated.manufacturer.is_none() {
            updated.manufacturer = existing.manufacturer.clone();
        }
        if updated.model.is_none() {
            updated.model = existing.model.clone();
        }
    }
    updated.updated_at = Utc::now();
    let result = crate::storage::update_camera(updated).map_err(|e| e.to_string())?;
    // 編輯後位址、帳密或設定可能已變；先讓進行中的冷啟動失效，再停止該
    // 攝影機所有暖流，避免冷啟動在 stop_camera 之後才插入。
    cancellation.cancel();
    pool.stop_camera(&camera_id).await;
    Ok(result)
}

#[tauri::command]
pub async fn backup_cameras(app: tauri::AppHandle) -> Result<Option<BackupResult>, String> {
    let cameras = crate::storage::load_cameras().map_err(|e| e.to_string())?;
    if cameras.is_empty() {
        return Err("目前沒有已儲存的攝影機可備份".to_string());
    }

    let default_name = format!(
        "onvif-viewer-backup-{}.json",
        chrono::Local::now().format("%Y%m%d")
    );
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog()
        .file()
        .set_title("備份已儲存攝影機")
        .set_file_name(&default_name)
        .add_filter("JSON 備份檔", &["json"])
        .save_file(move |file_path| {
            let _ = tx.send(file_path);
        });

    let Some(file_path) = rx.await.map_err(|_| "檔案對話框已中斷".to_string())? else {
        return Ok(None);
    };
    let path = file_path
        .into_path()
        .map_err(|e| format!("無法取得檔案路徑：{e}"))?;

    crate::storage::export_backup_to_path(&path, &cameras).map_err(|e| e.to_string())?;

    Ok(Some(BackupResult {
        file_path: path.to_string_lossy().to_string(),
        count: cameras.len(),
    }))
}

#[tauri::command]
pub async fn preview_restore_cameras(
    app: tauri::AppHandle,
) -> Result<Option<RestorePreview>, String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog()
        .file()
        .set_title("選擇攝影機備份檔")
        .add_filter("JSON 備份檔", &["json"])
        .pick_file(move |file_path| {
            let _ = tx.send(file_path);
        });

    let Some(file_path) = rx.await.map_err(|_| "檔案對話框已中斷".to_string())? else {
        return Ok(None);
    };
    let path = file_path
        .into_path()
        .map_err(|e| format!("無法取得檔案路徑：{e}"))?;

    let parsed = crate::storage::read_and_parse_backup(&path).map_err(|e| e.to_string())?;
    let current = crate::storage::load_cameras().map_err(|e| e.to_string())?;
    Ok(Some(crate::storage::compute_restore_preview(
        &current,
        &parsed,
        path.to_string_lossy().to_string(),
    )))
}

#[tauri::command]
pub async fn restore_cameras(
    file_path: String,
    mode: RestoreMode,
    pool: tauri::State<'_, Arc<StreamPool>>,
    cancellation: tauri::State<'_, PreviewCancellation>,
) -> Result<RestoreResult, String> {
    let result = crate::storage::restore_cameras_from_path(Path::new(&file_path), mode)
        .map_err(|e| e.to_string())?;
    // 整批還原後清單與憑證可能已變更，一律取消進行中的冷啟動並清空預覽池。
    cancellation.cancel();
    pool.stop_all().await;
    Ok(result)
}

#[tauri::command]
pub async fn start_preview(
    address: String,
    port: u16,
    username: String,
    password: String,
    stream_type: Option<String>,
    stream_uri: Option<String>,
    has_audio: Option<bool>,
    video_codec: Option<String>,
    include_audio: Option<bool>,
    camera_id: Option<String>,
    pool: tauri::State<'_, Arc<StreamPool>>,
    cancellation: tauri::State<'_, PreviewCancellation>,
) -> Result<PreviewSession, String> {
    let generation = cancellation.next_generation();
    let stream_type = stream_type.unwrap_or_else(|| "sub".to_string());
    let include_audio = include_audio.unwrap_or(false);
    let key = StreamKey::new(camera_id.clone(), &address, port, &stream_type);

    // 池內查找必須先於任何 ONVIF／音訊／codec 探測。命中時直接回傳既有
    // preview_url 與 session，不重啟 ffmpeg。
    if let Some(session) = pool.lookup(&key, include_audio).await {
        if !cancellation.is_current(generation) {
            return Err(PREVIEW_SUPERSEDED.to_string());
        }
        return Ok(session);
    }

    // The frontend caches the RTSP URI per camera/stream after the first
    // successful preview. Re-using it skips the ONVIF round-trip on re-open.
    let cached_uri = stream_uri.filter(|uri| is_rtsp_uri(uri));
    let rtsp_uri = match cached_uri {
        Some(uri) => uri,
        None => {
            // Some cameras never answer the ONVIF request, so bound it instead
            // of leaving the UI spinning forever.
            tokio::time::timeout(
                std::time::Duration::from_secs(20),
                crate::camera::get_stream_uri(&address, port, &username, &password, &stream_type),
            )
            .await
            .map_err(|_| {
                "取得 RTSP 串流位址逾時（20 秒），請確認攝影機的 RTSP 連線是否正常".to_string()
            })?
            .map_err(|e| e.to_string())?
        }
    };

    // 音訊與 codec 探測可以並行；快取提示優先，失敗則維持 None（未知），
    // 讓前端下次重新探測。
    let video_codec_hint = crate::stream::normalize_video_codec(video_codec.as_deref());
    let (has_audio, video_codec) = tokio::join!(
        async {
            match has_audio {
                Some(has_audio) => Some(has_audio),
                None => crate::stream::probe_has_audio(&rtsp_uri).await,
            }
        },
        async {
            match video_codec_hint {
                Some(video_codec) => Some(video_codec),
                None => crate::stream::probe_video_codec(&rtsp_uri).await,
            }
        }
    );

    if !cancellation.is_current(generation) {
        return Err(PREVIEW_SUPERSEDED.to_string());
    }

    let request = StreamRequest {
        key,
        rtsp_uri,
        has_audio,
        video_codec,
        include_audio,
    };
    pool.preview_if(request, || cancellation.is_current(generation))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn stop_preview(
    pool: tauri::State<'_, Arc<StreamPool>>,
    cancellation: tauri::State<'_, PreviewCancellation>,
) -> Result<(), String> {
    cancellation.cancel();
    pool.stop_all().await;
    Ok(())
}

/// 只停止指定攝影機的指定碼流；播放失敗時不應清空其他暖流。
#[tauri::command]
pub async fn stop_stream(
    camera_id: String,
    stream_type: Option<String>,
    pool: tauri::State<'_, Arc<StreamPool>>,
) -> Result<(), String> {
    let stream_type = stream_type.unwrap_or_else(|| "sub".to_string());
    pool.stop_stream(&camera_id, &stream_type).await;
    Ok(())
}

#[tauri::command]
pub fn check_ffmpeg() -> Result<FFmpegStatus, String> {
    use std::process::Command;

    let os = std::env::consts::OS;

    // Try to run ffmpeg -version to check if it's installed
    let output = Command::new("ffmpeg").arg("-version").output();

    match output {
        Ok(output) if output.status.success() => Ok(FFmpegStatus {
            installed: true,
            install_command: String::new(),
        }),
        _ => {
            let install_command = match os {
                "windows" => "winget install Gyan.FFmpeg".to_string(),
                "linux" => "apt install ffmpeg".to_string(),
                "macos" => "brew install ffmpeg".to_string(),
                _ => "Please install FFmpeg from https://ffmpeg.org/download.html".to_string(),
            };

            Ok(FFmpegStatus {
                installed: false,
                install_command,
            })
        }
    }
}

#[tauri::command]
pub async fn get_app_version(app: tauri::AppHandle) -> Result<String, String> {
    Ok(app.package_info().version.to_string())
}
