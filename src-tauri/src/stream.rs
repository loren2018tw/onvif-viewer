use crate::models::PreviewSession;
use anyhow::{Context, Result};
use axum::{
    body::Body,
    extract::{Path, State as AxumState},
    http::{Response, StatusCode},
    routing::get,
    Router,
};
use std::collections::HashMap;
use std::future::Future;
use std::path::{Component, Path as StdPath, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::{
    net::TcpListener,
    process::{Child, Command},
    sync::{oneshot, Mutex},
    time::{sleep, timeout, Duration, Instant},
};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x08000000;

/// 預覽池最多保留的暖流數量。
pub const MAX_POOL_STREAMS: usize = 8;

/// 預覽池的識別鍵。已儲存攝影機以 `(camera_id, stream_type)` 區分；沒有
/// `camera_id` 的臨時預覽則以 `(address:port, stream_type)` 區分。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum StreamKey {
    Camera {
        camera_id: String,
        stream_type: String,
    },
    Address {
        address: String,
        port: u16,
        stream_type: String,
    },
}

impl StreamKey {
    pub fn new(camera_id: Option<String>, address: &str, port: u16, stream_type: &str) -> Self {
        match camera_id.filter(|id| !id.is_empty()) {
            Some(camera_id) => Self::Camera {
                camera_id,
                stream_type: stream_type.to_string(),
            },
            None => Self::Address {
                address: address.to_string(),
                port,
                stream_type: stream_type.to_string(),
            },
        }
    }

    fn camera_id(&self) -> Option<&str> {
        match self {
            Self::Camera { camera_id, .. } => Some(camera_id),
            Self::Address { .. } => None,
        }
    }
}

/// 啟動一路暖流所需的資訊。RTSP URI、音訊能力與來源 codec 都由呼叫端先解析
/// （優先使用前端提示／預覽快取），池內命中時不會再走到這裡。
#[derive(Clone, Debug)]
pub struct StreamRequest {
    pub key: StreamKey,
    pub rtsp_uri: String,
    pub has_audio: Option<bool>,
    pub video_codec: Option<String>,
    pub include_audio: bool,
}

struct StreamResources {
    output_dir: PathBuf,
    ffmpeg: Option<Child>,
    shutdown_tx: Option<oneshot::Sender<()>>,
    #[cfg(test)]
    stop_hook: Option<Box<dyn FnOnce() + Send>>,
}

impl StreamResources {
    async fn stop(mut self) {
        if let Some(shutdown_tx) = self.shutdown_tx.take() {
            let _ = shutdown_tx.send(());
        }
        if let Some(mut ffmpeg) = self.ffmpeg.take() {
            let _ = ffmpeg.kill().await;
        }
        let _ = tokio::fs::remove_dir_all(&self.output_dir).await;
        #[cfg(test)]
        if let Some(stop_hook) = self.stop_hook.take() {
            stop_hook();
        }
    }

    fn stop_sync(mut self) {
        if let Some(shutdown_tx) = self.shutdown_tx.take() {
            let _ = shutdown_tx.send(());
        }
        if let Some(mut ffmpeg) = self.ffmpeg.take() {
            let _ = ffmpeg.start_kill();
            let _ = ffmpeg.try_wait();
        }
        let _ = std::fs::remove_dir_all(&self.output_dir);
        #[cfg(test)]
        if let Some(stop_hook) = self.stop_hook.take() {
            stop_hook();
        }
    }
}

struct StartedStream {
    session: PreviewSession,
    resources: StreamResources,
}

struct WarmStream {
    session: PreviewSession,
    resources: StreamResources,
    last_used: u64,
}

impl WarmStream {
    fn from_started(started: StartedStream, last_used: u64) -> Self {
        Self {
            session: started.session,
            resources: started.resources,
            last_used,
        }
    }

    fn session(&self, reused: bool) -> PreviewSession {
        let mut session = self.session.clone();
        session.reused = reused;
        session
    }
}

/// 可注入的暖流啟動器。正式流程由 ffmpeg + HLS 伺服器實作；單元測試以 fake
/// factory 記錄 start/stop，不連真相機也不執行 ffmpeg。
trait StreamFactory: Send + Sync {
    fn start<'a>(
        &'a self,
        request: StreamRequest,
    ) -> Pin<Box<dyn Future<Output = Result<StartedStream>> + Send + 'a>>;
}

struct RealStreamFactory {
    ffmpeg_checked: AtomicBool,
}

impl RealStreamFactory {
    fn new() -> Self {
        Self {
            ffmpeg_checked: AtomicBool::new(false),
        }
    }

    async fn start_stream(&self, request: StreamRequest) -> Result<StartedStream> {
        // Verify ffmpeg is available once per app run. Stream starts are
        // serialized by the pool lock, so a plain check/store is sufficient.
        if !self.ffmpeg_checked.load(Ordering::SeqCst) {
            let mut version_cmd = Command::new("ffmpeg");
            version_cmd
                .arg("-version")
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            hide_window(&mut version_cmd);
            version_cmd
                .status()
                .await
                .context("找不到 ffmpeg，請先安裝 ffmpeg")?;
            self.ffmpeg_checked.store(true, Ordering::SeqCst);
        }

        let session_id = uuid::Uuid::new_v4().to_string();
        let output_dir = std::env::temp_dir()
            .join("onvif-viewer-preview")
            .join(&session_id);
        std::fs::create_dir_all(&output_dir).context("無法建立預覽輸出目錄")?;
        let playlist_path = output_dir.join("index.m3u8");
        let segment_pattern = output_dir.join("segment_%03d.ts");
        let ffmpeg_log_path = output_dir.join("ffmpeg.log");

        // Bind the local HLS server before starting ffmpeg so a bind failure
        // does not leave a process or output directory behind.
        let listener = match TcpListener::bind("127.0.0.1:0").await {
            Ok(listener) => listener,
            Err(err) => {
                let _ = std::fs::remove_dir_all(&output_dir);
                return Err(err.into());
            }
        };
        let port = listener.local_addr()?.port();
        let preview_url = format!(
            "http://127.0.0.1:{}/preview/{}/index.m3u8",
            port, session_id
        );

        // Spawn FFmpeg: RTSP → HLS (video + optional audio). The probe
        // configuration is deliberately the known-good default; see
        // docs/adr/0001-preview-probe-policy.md.
        let started_at = Instant::now();
        let mut ffmpeg = match spawn_hls_ffmpeg(
            &request.rtsp_uri,
            request.video_codec.as_deref(),
            request.include_audio,
            &segment_pattern,
            &playlist_path,
            &ffmpeg_log_path,
        ) {
            Ok(ffmpeg) => ffmpeg,
            Err(err) => {
                let _ = std::fs::remove_dir_all(&output_dir);
                return Err(err);
            }
        };

        if let Err(err) = wait_for_playlist(&mut ffmpeg, &playlist_path).await {
            let _ = ffmpeg.kill().await;
            let details = read_ffmpeg_log(&ffmpeg_log_path).await;
            let _ = std::fs::remove_dir_all(&output_dir);
            let elapsed = started_at.elapsed().as_secs_f32();
            let err = err.context(format!("ffmpeg 啟動耗時 {elapsed:.1} 秒"));
            return Err(match details {
                Some(details) => err.context(format!("ffmpeg 輸出：{details}")),
                None => err,
            });
        }

        let (shutdown_tx, shutdown_rx) = oneshot::channel();
        let state = PreviewState {
            output_dir: Arc::new(output_dir.clone()),
            session_id: Arc::new(session_id.clone()),
        };

        let app = Router::new()
            .route(
                "/preview/:session_id/index.m3u8",
                get(hls_file_handler_index),
            )
            .route("/preview/:session_id/*file", get(hls_file_handler))
            .with_state(state);

        tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = shutdown_rx.await;
                })
                .await
                .ok();
        });

        Ok(StartedStream {
            session: PreviewSession {
                session_id,
                preview_url,
                stream_uri: request.rtsp_uri,
                has_audio: request.has_audio,
                video_codec: request.video_codec,
                audio_included: request.include_audio,
                reused: false,
            },
            resources: StreamResources {
                output_dir,
                ffmpeg: Some(ffmpeg),
                shutdown_tx: Some(shutdown_tx),
                #[cfg(test)]
                stop_hook: None,
            },
        })
    }
}

impl StreamFactory for RealStreamFactory {
    fn start<'a>(
        &'a self,
        request: StreamRequest,
    ) -> Pin<Box<dyn Future<Output = Result<StartedStream>> + Send + 'a>> {
        Box::pin(async move { self.start_stream(request).await })
    }
}

#[derive(Clone)]
struct PreviewState {
    output_dir: Arc<PathBuf>,
    session_id: Arc<String>,
}

struct PoolInner {
    streams: HashMap<StreamKey, WarmStream>,
    next_sequence: u64,
}

impl PoolInner {
    fn new() -> Self {
        Self {
            streams: HashMap::new(),
            next_sequence: 0,
        }
    }

    fn next_sequence(&mut self) -> u64 {
        let sequence = self.next_sequence;
        self.next_sequence += 1;
        sequence
    }

    fn touch(&mut self, key: &StreamKey, include_audio: bool) -> Option<PreviewSession> {
        if self.streams.get(key)?.session.audio_included != include_audio {
            return None;
        }
        let sequence = self.next_sequence();
        let stream = self.streams.get_mut(key)?;
        stream.last_used = sequence;
        Some(stream.session(true))
    }

    fn oldest_key(&self) -> Option<StreamKey> {
        self.streams
            .iter()
            .min_by_key(|(_, stream)| stream.last_used)
            .map(|(key, _)| key.clone())
    }
}

/// 最多八路的預覽池。池內命中直接回傳既有工作階段；冷啟動才解析 RTSP／
/// 音訊／codec 並啟動新的 ffmpeg。LRU 使用單調序號，不依賴 wall-clock。
pub struct StreamPool {
    inner: Mutex<PoolInner>,
    /// 序列化冷啟動；只在 `preview_if` 的冷啟動路徑持有。查詢、停止與 LRU
    /// 淘汰都只鎖 `inner`，避免 3–7 秒的 ffmpeg 啟動阻塞暖流切換。
    start_lock: Mutex<()>,
    factory: Box<dyn StreamFactory>,
}

impl StreamPool {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(PoolInner::new()),
            start_lock: Mutex::new(()),
            factory: Box::new(RealStreamFactory::new()),
        }
    }

    #[cfg(test)]
    fn with_factory(factory: Box<dyn StreamFactory>) -> Self {
        Self {
            inner: Mutex::new(PoolInner::new()),
            start_lock: Mutex::new(()),
            factory,
        }
    }

    /// 只查池並更新 LRU，不做任何網路探測。呼叫端必須先查池，再解析
    /// ONVIF／音訊／codec，確保暖流重用不會多花探測時間。
    pub async fn lookup(&self, key: &StreamKey, include_audio: bool) -> Option<PreviewSession> {
        let mut inner = self.inner.lock().await;
        inner.touch(key, include_audio)
    }

    /// 池內命中回傳 `reused = true`；否則淘汰 LRU 後啟動新的一路。
    pub async fn preview(&self, request: StreamRequest) -> Result<PreviewSession> {
        self.preview_if(request, || true).await
    }

    /// 與 `preview` 相同，但在啟動前後檢查請求是否仍是最新的一筆。若請求已
    /// 被較新的操作取代，剛啟動的資源會立刻停止，不會污染池。
    pub async fn preview_if<F>(
        &self,
        request: StreamRequest,
        is_current: F,
    ) -> Result<PreviewSession>
    where
        F: Fn() -> bool + Send,
    {
        // 短鎖查詢：命中立刻回傳，不等待 start_lock。
        {
            let mut inner = self.inner.lock().await;
            if let Some(session) = inner.touch(&request.key, request.include_audio) {
                return Ok(session);
            }
        }

        if !is_current() {
            anyhow::bail!("預覽請求已被較新的操作取代");
        }

        // 冷啟動序列化。暖流查詢、停止與 LRU 淘汰都只鎖 inner，不會被
        // 3–7 秒的 ffmpeg 啟動阻塞。
        let _start_guard = self.start_lock.lock().await;

        if !is_current() {
            anyhow::bail!("預覽請求已被較新的操作取代");
        }

        // 等待 start_lock 期間，其他冷啟動可能已完成並插入同一個 key。
        // 若音訊設定不同，先移除同 key 舊暖流再檢查池容量，避免誤淘汰其他攝影機。
        let victims = {
            let mut inner = self.inner.lock().await;

            if let Some(session) = inner.touch(&request.key, request.include_audio) {
                return Ok(session);
            }

            if !is_current() {
                anyhow::bail!("預覽請求已被較新的操作取代");
            }

            let mut victims = Vec::new();
            if let Some(stale) = inner.streams.remove(&request.key) {
                victims.push(stale);
            }
            while inner.streams.len() >= MAX_POOL_STREAMS {
                let Some(victim) = inner.oldest_key() else {
                    break;
                };
                if let Some(stream) = inner.streams.remove(&victim) {
                    victims.push(stream);
                }
            }
            victims
        };

        for victim in victims {
            victim.resources.stop().await;
        }

        if !is_current() {
            anyhow::bail!("預覽請求已被較新的操作取代");
        }

        // 啟動 ffmpeg／HLS 時只持有 start_lock，不持有 inner；因此暖流
        // lookup 仍可立即回傳。
        let key = request.key.clone();
        let started = self.factory.start(request).await?;

        if !is_current() {
            started.resources.stop().await;
            anyhow::bail!("預覽請求已被較新的操作取代");
        }

        let mut inner = self.inner.lock().await;

        // 在最後一次取得 inner 時再檢查，避免刪除／編輯攝影機的
        // stop_camera 已經先跑完，而這次冷啟動仍把暖流插回池內。
        if !is_current() {
            drop(inner);
            started.resources.stop().await;
            anyhow::bail!("預覽請求已被較新的操作取代");
        }

        let sequence = inner.next_sequence();
        let stream = WarmStream::from_started(started, sequence);
        let session = stream.session(false);
        inner.streams.insert(key, stream);
        Ok(session)
    }

    pub async fn stop_all(&self) {
        let streams: Vec<WarmStream> = {
            let mut inner = self.inner.lock().await;
            inner.streams.drain().map(|(_, stream)| stream).collect()
        };
        for stream in streams {
            stream.resources.stop().await;
        }
    }

    /// 只停止指定攝影機的指定碼流。
    pub async fn stop_stream(&self, camera_id: &str, stream_type: &str) {
        let key = StreamKey::Camera {
            camera_id: camera_id.to_string(),
            stream_type: stream_type.to_string(),
        };
        let stream = {
            let mut inner = self.inner.lock().await;
            inner.streams.remove(&key)
        };
        if let Some(stream) = stream {
            stream.resources.stop().await;
        }
    }

    /// 停止指定攝影機在池內的所有暖流（主／副碼流都包含）。
    pub async fn stop_camera(&self, camera_id: &str) {
        let streams: Vec<WarmStream> = {
            let mut inner = self.inner.lock().await;
            let keys: Vec<StreamKey> = inner
                .streams
                .keys()
                .filter(|key| key.camera_id() == Some(camera_id))
                .cloned()
                .collect();
            keys.into_iter()
                .filter_map(|key| inner.streams.remove(&key))
                .collect()
        };
        for stream in streams {
            stream.resources.stop().await;
        }
    }

    /// App 關閉時使用：同步 kill ffmpeg、送 HLS shutdown、移除輸出目錄。
    pub fn stop_all_sync(&self) {
        let mut inner = self.inner.blocking_lock();
        let streams: Vec<WarmStream> = inner.streams.drain().map(|(_, stream)| stream).collect();
        for stream in streams {
            stream.resources.stop_sync();
        }
    }

    #[cfg(test)]
    async fn keys(&self) -> Vec<StreamKey> {
        self.inner.lock().await.streams.keys().cloned().collect()
    }

    #[cfg(test)]
    async fn len(&self) -> usize {
        self.inner.lock().await.streams.len()
    }
}

impl Drop for StreamPool {
    fn drop(&mut self) {
        // Normal shutdown calls `stop_all_sync` explicitly. This is a best-effort
        // fallback for other drop paths; ffmpeg also has kill_on_drop enabled.
        if let Ok(mut inner) = self.inner.try_lock() {
            let streams: Vec<WarmStream> =
                inner.streams.drain().map(|(_, stream)| stream).collect();
            for stream in streams {
                stream.resources.stop_sync();
            }
        }
    }
}

fn hide_window(cmd: &mut Command) {
    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    {
        let _ = cmd;
    }
}

/// H.264 來源直接 copy，避免二次壓縮；HEVC 與未知 codec 轉成 H.264，
/// 讓 WebKitGTK 可以播放。
fn video_encoder_args(video_codec: Option<&str>) -> &'static [&'static str] {
    if video_codec
        .map(|codec| codec.eq_ignore_ascii_case("h264"))
        .unwrap_or(false)
    {
        &["-c:v", "copy"]
    } else {
        &[
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-tune",
            "zerolatency",
            "-pix_fmt",
            "yuv420p",
            "-g",
            "30",
            "-sc_threshold",
            "0",
        ]
    }
}

pub fn normalize_video_codec(codec: Option<&str>) -> Option<String> {
    codec
        .map(str::trim)
        .filter(|codec| !codec.is_empty())
        .map(|codec| codec.to_ascii_lowercase())
}

/// 預設預覽採純視訊單軌（`-an`）避免雙軌 MSE 切換死鎖；僅在使用者開啟聲音時混流 AAC。
fn audio_stream_args(include_audio: bool) -> (&'static [&'static str], &'static [&'static str]) {
    if include_audio {
        (
            &["-map", "0:v:0", "-map", "0:a:0?"],
            &["-c:a", "aac", "-ar", "48000", "-b:a", "128k"],
        )
    } else {
        (&["-map", "0:v:0", "-an"], &[])
    }
}

fn spawn_hls_ffmpeg(
    rtsp_uri: &str,
    video_codec: Option<&str>,
    include_audio: bool,
    segment_pattern: &StdPath,
    playlist_path: &StdPath,
    log_path: &StdPath,
) -> Result<Child> {
    let mut ffmpeg = Command::new("ffmpeg");
    ffmpeg.args(["-hide_banner", "-loglevel", "error"]);

    let (map_args, audio_codec_args) = audio_stream_args(include_audio);

    ffmpeg.args(["-rtsp_transport", "tcp", "-i", rtsp_uri]);
    ffmpeg.args(map_args);
    ffmpeg.args(video_encoder_args(video_codec));
    ffmpeg.args(audio_codec_args);
    ffmpeg
        .args([
            "-f",
            "hls",
            "-hls_time",
            "1",
            "-hls_list_size",
            "3",
            "-hls_flags",
            "delete_segments+append_list+independent_segments+omit_endlist",
            "-hls_segment_filename",
        ])
        .arg(segment_pattern.as_os_str())
        .arg(playlist_path.as_os_str())
        .stdout(Stdio::null())
        .stderr(Stdio::from(
            std::fs::File::create(log_path).context("無法建立預覽記錄檔")?,
        ))
        .kill_on_drop(true);
    hide_window(&mut ffmpeg);
    ffmpeg.spawn().context("無法啟動 ffmpeg")
}

/// First line of `ffmpeg -version`, used by the diagnose report.
pub fn ffmpeg_version() -> Option<String> {
    let mut cmd = std::process::Command::new("ffmpeg");
    cmd.arg("-version")
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let output = cmd.output().ok()?;
    if !output.status.success() {
        return None;
    }

    String::from_utf8_lossy(&output.stdout)
        .lines()
        .next()
        .map(str::to_string)
}

pub fn probe_mode_description() -> &'static str {
    "一般 probe（無低延遲參數）"
}

pub fn preview_pipeline_description() -> &'static str {
    "8 路預覽池（LRU 淘汰）；H.264 直接 copy，HEVC／其他轉 libx264；預設純視訊、按需啟用音訊"
}

pub async fn probe_has_audio(rtsp_uri: &str) -> Option<bool> {
    let mut ffprobe = Command::new("ffprobe");
    ffprobe
        .args([
            "-v",
            "error",
            "-rtsp_transport",
            "tcp",
            "-select_streams",
            "a",
            "-show_entries",
            "stream=index",
            "-of",
            "csv=p=0",
            rtsp_uri,
        ])
        .kill_on_drop(true);
    hide_window(&mut ffprobe);

    // 音訊偵測只是附加功能，不能讓它卡住整個預覽流程；失敗時回傳「未知」，
    // 讓前端不要把它當成「沒有音訊」快取起來。
    match timeout(Duration::from_secs(5), ffprobe.output()).await {
        Ok(Ok(output)) if output.status.success() => {
            Some(!String::from_utf8_lossy(&output.stdout).trim().is_empty())
        }
        Ok(Ok(output)) => {
            eprintln!(
                "ffprobe 音訊偵測失敗（狀態碼: {}），音訊能力未知",
                output.status
            );
            None
        }
        Ok(Err(err)) => {
            eprintln!("ffprobe 音訊偵測失敗，音訊能力未知：{err}");
            None
        }
        Err(_) => {
            eprintln!("ffprobe 音訊偵測逾時，音訊能力未知");
            None
        }
    }
}

/// 冷啟動時取得第一個視訊流的 codec_name。失敗或未知回傳 `None`，下次
/// 冷啟動會重新探測；ffmpeg 則走 libx264 fallback。
pub async fn probe_video_codec(rtsp_uri: &str) -> Option<String> {
    let mut ffprobe = Command::new("ffprobe");
    ffprobe
        .args([
            "-v",
            "error",
            "-rtsp_transport",
            "tcp",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=codec_name",
            "-of",
            "csv=p=0",
            rtsp_uri,
        ])
        .kill_on_drop(true);
    hide_window(&mut ffprobe);

    match timeout(Duration::from_secs(5), ffprobe.output()).await {
        Ok(Ok(output)) if output.status.success() => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            normalize_video_codec(stdout.lines().next())
        }
        Ok(Ok(output)) => {
            eprintln!(
                "ffprobe codec 偵測失敗（狀態碼: {}），改用 libx264",
                output.status
            );
            None
        }
        Ok(Err(err)) => {
            eprintln!("ffprobe codec 偵測失敗，改用 libx264：{err}");
            None
        }
        Err(_) => {
            eprintln!("ffprobe codec 偵測逾時，改用 libx264");
            None
        }
    }
}

async fn read_ffmpeg_log(log_path: &StdPath) -> Option<String> {
    let content = tokio::fs::read_to_string(log_path).await.ok()?;
    let lines: Vec<&str> = content
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    if lines.is_empty() {
        return None;
    }

    let start = lines.len().saturating_sub(5);
    Some(lines[start..].join(" | "))
}

async fn wait_for_playlist(ffmpeg: &mut Child, playlist_path: &StdPath) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(10);

    loop {
        if playlist_path.exists() {
            let metadata = std::fs::metadata(playlist_path).context("無法讀取預覽播放清單")?;
            if metadata.len() > 0 {
                return Ok(());
            }
        }

        if let Some(status) = ffmpeg.try_wait().context("無法確認 ffmpeg 狀態")? {
            anyhow::bail!("ffmpeg 預覽程序提前結束（狀態碼: {}）", status);
        }

        if Instant::now() >= deadline {
            anyhow::bail!("預覽來源建立逾時，尚未產生播放清單");
        }

        sleep(Duration::from_millis(200)).await;
    }
}

async fn hls_file_handler_index(
    Path(session_id): Path<String>,
    AxumState(state): AxumState<PreviewState>,
) -> Result<Response<Body>, StatusCode> {
    if session_id != *state.session_id {
        return Err(StatusCode::NOT_FOUND);
    }
    serve_file(&state.output_dir, "index.m3u8").await
}

async fn hls_file_handler(
    Path((session_id, file)): Path<(String, String)>,
    AxumState(state): AxumState<PreviewState>,
) -> Result<Response<Body>, StatusCode> {
    if session_id != *state.session_id {
        return Err(StatusCode::NOT_FOUND);
    }
    let safe_path = sanitize_relative_path(&file).ok_or(StatusCode::BAD_REQUEST)?;
    serve_file(&state.output_dir, safe_path.to_str().unwrap()).await
}

async fn serve_file(
    output_dir: &std::path::Path,
    file: &str,
) -> Result<Response<Body>, StatusCode> {
    let target_path = output_dir.join(file);
    let content = tokio::fs::read(&target_path)
        .await
        .map_err(|_| StatusCode::NOT_FOUND)?;

    Response::builder()
        .status(StatusCode::OK)
        .header("Content-Type", content_type_for_path(&target_path))
        .header("Cache-Control", "no-cache, no-store, must-revalidate")
        .header("Access-Control-Allow-Origin", "*")
        .body(Body::from(content))
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
}

fn sanitize_relative_path(path: &str) -> Option<PathBuf> {
    let candidate = PathBuf::from(path);
    if candidate.components().any(|component| {
        matches!(
            component,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        )
    }) {
        return None;
    }
    Some(candidate)
}

fn content_type_for_path(path: &StdPath) -> &'static str {
    match path.extension().and_then(|ext| ext.to_str()) {
        Some("m3u8") => "application/vnd.apple.mpegurl",
        Some("ts") => "video/mp2t",
        Some("mp4") => "video/mp4",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex as StdMutex;
    use tokio::sync::Notify;

    #[derive(Clone)]
    struct StartGate {
        entered: Arc<Notify>,
        release: Arc<Notify>,
    }

    #[derive(Clone, Default)]
    struct FakeFactory {
        starts: Arc<StdMutex<Vec<StreamKey>>>,
        stops: Arc<StdMutex<Vec<StreamKey>>>,
        failures: Arc<StdMutex<Vec<StreamKey>>>,
        output_dirs: Arc<StdMutex<Vec<PathBuf>>>,
        gate: Arc<StdMutex<Option<StartGate>>>,
    }

    impl FakeFactory {
        fn fail(&self, key: StreamKey) {
            self.failures.lock().unwrap().push(key);
        }

        fn block_next_start(&self) -> StartGate {
            let gate = StartGate {
                entered: Arc::new(Notify::new()),
                release: Arc::new(Notify::new()),
            };
            *self.gate.lock().unwrap() = Some(gate.clone());
            gate
        }

        fn start_count(&self) -> usize {
            self.starts.lock().unwrap().len()
        }

        fn stop_count(&self) -> usize {
            self.stops.lock().unwrap().len()
        }

        fn stopped(&self) -> Vec<StreamKey> {
            self.stops.lock().unwrap().clone()
        }

        fn output_dirs(&self) -> Vec<PathBuf> {
            self.output_dirs.lock().unwrap().clone()
        }
    }

    impl StreamFactory for FakeFactory {
        fn start<'a>(
            &'a self,
            request: StreamRequest,
        ) -> Pin<Box<dyn Future<Output = Result<StartedStream>> + Send + 'a>> {
            Box::pin(async move {
                let key = request.key.clone();
                self.starts.lock().unwrap().push(key.clone());

                let gate = { self.gate.lock().unwrap().take() };
                if let Some(gate) = gate {
                    gate.entered.notify_one();
                    gate.release.notified().await;
                }

                if self.failures.lock().unwrap().contains(&key) {
                    anyhow::bail!("fake stream factory failure");
                }

                let output_dir = std::env::temp_dir()
                    .join(format!("onvif-viewer-pool-test-{}", uuid::Uuid::new_v4()));
                std::fs::create_dir_all(&output_dir).unwrap();
                self.output_dirs.lock().unwrap().push(output_dir.clone());

                let stops = self.stops.clone();
                let stopped_key = key.clone();
                Ok(StartedStream {
                    session: PreviewSession {
                        session_id: uuid::Uuid::new_v4().to_string(),
                        preview_url: format!("http://127.0.0.1/fake/{}", uuid::Uuid::new_v4()),
                        stream_uri: request.rtsp_uri,
                        has_audio: request.has_audio,
                        video_codec: request.video_codec,
                        audio_included: request.include_audio,
                        reused: false,
                    },
                    resources: StreamResources {
                        output_dir,
                        ffmpeg: None,
                        shutdown_tx: None,
                        stop_hook: Some(Box::new(move || {
                            stops.lock().unwrap().push(stopped_key);
                        })),
                    },
                })
            })
        }
    }

    fn camera_key(camera_id: &str, stream_type: &str) -> StreamKey {
        StreamKey::new(Some(camera_id.to_string()), "10.0.0.1", 80, stream_type)
    }

    fn request(key: StreamKey) -> StreamRequest {
        StreamRequest {
            key,
            rtsp_uri: "rtsp://fake/stream".to_string(),
            has_audio: Some(true),
            video_codec: Some("h264".to_string()),
            include_audio: false,
        }
    }

    fn pool_with(factory: &FakeFactory) -> StreamPool {
        StreamPool::with_factory(Box::new(factory.clone()))
    }

    #[tokio::test]
    async fn same_key_reuses_without_second_start() {
        let factory = FakeFactory::default();
        let pool = pool_with(&factory);
        let key = camera_key("camera-a", "sub");

        let first = pool.preview(request(key.clone())).await.unwrap();
        let second = pool.preview(request(key)).await.unwrap();

        assert!(!first.reused);
        assert!(second.reused);
        assert_eq!(first.session_id, second.session_id);
        assert_eq!(first.preview_url, second.preview_url);
        assert_eq!(factory.start_count(), 1);
        assert_eq!(pool.len().await, 1);
    }

    #[tokio::test]
    async fn lookup_hit_is_reused_without_starting_again() {
        let factory = FakeFactory::default();
        let pool = pool_with(&factory);
        let key = camera_key("camera-a", "sub");

        pool.preview(request(key.clone())).await.unwrap();
        let cached = pool.lookup(&key, false).await.unwrap();

        assert!(cached.reused);
        assert_eq!(factory.start_count(), 1);
    }

    #[tokio::test]
    async fn warm_lookup_is_not_blocked_by_cold_start() {
        let factory = FakeFactory::default();
        let pool = Arc::new(pool_with(&factory));
        let warm_key = camera_key("camera-a", "sub");

        pool.preview(request(warm_key.clone())).await.unwrap();

        let gate = factory.block_next_start();
        let cold_key = camera_key("camera-b", "sub");
        let pool_for_start = pool.clone();
        let cold_start =
            tokio::spawn(async move { pool_for_start.preview(request(cold_key)).await });

        gate.entered.notified().await;

        // 冷啟動卡在 factory 時，暖流查詢仍必須立刻完成，不能等 start_lock。
        let looked_up = timeout(Duration::from_millis(100), pool.lookup(&warm_key, false)).await;
        assert!(looked_up.is_ok(), "warm lookup was blocked by cold start");
        assert!(looked_up.unwrap().is_some());

        gate.release.notify_one();
        let cold_session = cold_start.await.unwrap().unwrap();
        assert!(!cold_session.reused);
        assert_eq!(pool.len().await, 2);

        let keys = pool.keys().await;
        assert!(keys.contains(&warm_key));
        assert!(keys.contains(&camera_key("camera-b", "sub")));
    }

    #[tokio::test]
    async fn cancellation_after_start_stops_resources_without_inserting() {
        let factory = FakeFactory::default();
        let pool = Arc::new(pool_with(&factory));
        let gate = factory.block_next_start();
        let key = camera_key("camera-a", "sub");
        let key_for_assert = key.clone();
        let current = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let current_for_start = current.clone();
        let pool_for_start = pool.clone();

        let cold_start = tokio::spawn(async move {
            pool_for_start
                .preview_if(request(key), || {
                    current_for_start.load(std::sync::atomic::Ordering::SeqCst)
                })
                .await
        });

        gate.entered.notified().await;
        current.store(false, std::sync::atomic::Ordering::SeqCst);
        gate.release.notify_one();

        let result = cold_start.await.unwrap();
        assert!(result.is_err());
        assert_eq!(pool.len().await, 0);
        assert_eq!(factory.stopped(), vec![key_for_assert]);
    }

    #[tokio::test]
    async fn lru_evicts_least_recently_used_stream() {
        let factory = FakeFactory::default();
        let pool = pool_with(&factory);
        let initial_keys: Vec<StreamKey> = (0..MAX_POOL_STREAMS)
            .map(|index| camera_key(&format!("camera-{index}"), "sub"))
            .collect();
        let extra = camera_key("camera-extra", "sub");

        for key in &initial_keys {
            pool.preview(request(key.clone())).await.unwrap();
        }
        // camera-0 再次被檢視，camera-1 成為最久沒看的一路。
        pool.preview(request(initial_keys[0].clone())).await.unwrap();
        pool.preview(request(extra.clone())).await.unwrap();

        let keys = pool.keys().await;
        assert!(keys.contains(&initial_keys[0]));
        assert!(!keys.contains(&initial_keys[1]));
        for key in &initial_keys[2..] {
            assert!(keys.contains(key));
        }
        assert!(keys.contains(&extra));
        assert_eq!(pool.len().await, MAX_POOL_STREAMS);
        assert_eq!(factory.start_count(), MAX_POOL_STREAMS + 1);
        assert_eq!(factory.stopped(), vec![initial_keys[1].clone()]);
    }

    #[tokio::test]
    async fn pool_never_exceeds_max_streams() {
        let factory = FakeFactory::default();
        let pool = pool_with(&factory);
        let total_requests = MAX_POOL_STREAMS + 2;

        for index in 0..total_requests {
            let key = camera_key(&format!("camera-{index}"), "sub");
            pool.preview(request(key)).await.unwrap();
            assert!(pool.len().await <= MAX_POOL_STREAMS);
        }

        assert_eq!(pool.len().await, MAX_POOL_STREAMS);
        assert_eq!(factory.start_count(), total_requests);
        assert_eq!(factory.stop_count(), 2);
    }

    #[tokio::test]
    async fn stop_all_clears_pool_and_removes_output_dirs() {
        let factory = FakeFactory::default();
        let pool = pool_with(&factory);
        let a = camera_key("camera-a", "sub");
        let b = camera_key("camera-b", "sub");

        pool.preview(request(a.clone())).await.unwrap();
        pool.preview(request(b)).await.unwrap();
        let output_dirs = factory.output_dirs();

        pool.stop_all().await;

        assert_eq!(pool.len().await, 0);
        assert_eq!(factory.stop_count(), 2);
        for dir in output_dirs {
            assert!(!dir.exists());
        }

        let restarted = pool.preview(request(a)).await.unwrap();
        assert!(!restarted.reused);
        assert_eq!(factory.start_count(), 3);
    }

    #[test]
    fn stop_all_sync_stops_streams_without_async_runtime() {
        let factory = FakeFactory::default();
        let pool = pool_with(&factory);

        {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async {
                pool.preview(request(camera_key("camera-a", "sub")))
                    .await
                    .unwrap();
                pool.preview(request(camera_key("camera-b", "main")))
                    .await
                    .unwrap();
            });
        }

        pool.stop_all_sync();

        assert_eq!(factory.stop_count(), 2);
    }

    #[tokio::test]
    async fn stale_preview_does_not_start_a_stream() {
        let factory = FakeFactory::default();
        let pool = pool_with(&factory);

        let result = pool
            .preview_if(request(camera_key("camera-a", "sub")), || false)
            .await;

        assert!(result.is_err());
        assert_eq!(factory.start_count(), 0);
        assert_eq!(pool.len().await, 0);
    }

    #[tokio::test]
    async fn failed_cold_start_does_not_pollute_pool() {
        let factory = FakeFactory::default();
        let pool = pool_with(&factory);
        let a = camera_key("camera-a", "sub");
        let b = camera_key("camera-b", "sub");
        factory.fail(b.clone());

        pool.preview(request(a.clone())).await.unwrap();
        let error = pool.preview(request(b.clone())).await.unwrap_err();

        assert!(error.to_string().contains("fake stream factory failure"));
        assert_eq!(pool.len().await, 1);
        assert_eq!(factory.stopped(), Vec::<StreamKey>::new());
        let keys = pool.keys().await;
        assert!(keys.contains(&a));
        assert!(!keys.contains(&b));

        let c = camera_key("camera-c", "sub");
        pool.preview(request(c)).await.unwrap();
        assert_eq!(pool.len().await, 2);
    }

    #[tokio::test]
    async fn main_and_sub_streams_are_distinct_keys() {
        let factory = FakeFactory::default();
        let pool = pool_with(&factory);
        let main = camera_key("camera-a", "main");
        let sub = camera_key("camera-a", "sub");

        let main_session = pool.preview(request(main.clone())).await.unwrap();
        let sub_session = pool.preview(request(sub.clone())).await.unwrap();
        let main_again = pool.preview(request(main)).await.unwrap();

        assert!(!main_session.reused);
        assert!(!sub_session.reused);
        assert_ne!(main_session.session_id, sub_session.session_id);
        assert!(main_again.reused);
        assert_eq!(factory.start_count(), 2);
        assert_eq!(pool.len().await, 2);
    }

    #[tokio::test]
    async fn address_key_separates_port_and_stream_type() {
        let factory = FakeFactory::default();
        let pool = pool_with(&factory);
        let port_80_sub = StreamKey::new(None, "10.0.0.9", 80, "sub");
        let port_81_sub = StreamKey::new(None, "10.0.0.9", 81, "sub");
        let port_80_main = StreamKey::new(None, "10.0.0.9", 80, "main");

        pool.preview(request(port_80_sub)).await.unwrap();
        pool.preview(request(port_81_sub)).await.unwrap();
        pool.preview(request(port_80_main)).await.unwrap();

        assert_eq!(factory.start_count(), 3);
        assert_eq!(pool.len().await, 3);
    }

    #[tokio::test]
    async fn stop_stream_only_stops_the_requested_stream() {
        let factory = FakeFactory::default();
        let pool = pool_with(&factory);
        let main = camera_key("camera-a", "main");
        let sub = camera_key("camera-a", "sub");

        pool.preview(request(main.clone())).await.unwrap();
        pool.preview(request(sub.clone())).await.unwrap();
        pool.stop_stream("camera-a", "main").await;

        let keys = pool.keys().await;
        assert!(!keys.contains(&main));
        assert!(keys.contains(&sub));
        assert_eq!(factory.stopped(), vec![main]);
        assert_eq!(pool.len().await, 1);
    }

    #[tokio::test]
    async fn stop_camera_stops_all_stream_types() {
        let factory = FakeFactory::default();
        let pool = pool_with(&factory);
        let a_main = camera_key("camera-a", "main");
        let a_sub = camera_key("camera-a", "sub");
        let b_sub = camera_key("camera-b", "sub");

        pool.preview(request(a_main.clone())).await.unwrap();
        pool.preview(request(a_sub.clone())).await.unwrap();
        pool.preview(request(b_sub.clone())).await.unwrap();
        pool.stop_camera("camera-a").await;

        let keys = pool.keys().await;
        assert!(!keys.contains(&a_main));
        assert!(!keys.contains(&a_sub));
        assert!(keys.contains(&b_sub));
        assert_eq!(factory.stop_count(), 2);
        assert_eq!(pool.len().await, 1);
    }

    #[test]
    fn h264_source_uses_stream_copy() {
        let args = video_encoder_args(Some("h264"));

        assert!(args.windows(2).any(|pair| pair == ["-c:v", "copy"]));
        assert!(!args.contains(&"libx264"));
    }

    #[test]
    fn hevc_source_uses_libx264() {
        let args = video_encoder_args(Some("hevc"));

        assert!(args.windows(2).any(|pair| pair == ["-c:v", "libx264"]));
        assert!(!args.contains(&"copy"));
    }

    #[test]
    fn unknown_or_missing_codec_falls_back_to_libx264() {
        for codec in [None, Some("mpeg4"), Some("")] {
            let args = video_encoder_args(codec);

            assert!(args.windows(2).any(|pair| pair == ["-c:v", "libx264"]));
            assert!(!args.contains(&"copy"));
        }
    }

    #[test]
    fn normalizes_codec_hints() {
        assert_eq!(
            normalize_video_codec(Some(" H264 ")),
            Some("h264".to_string())
        );
        assert_eq!(
            normalize_video_codec(Some("hevc")),
            Some("hevc".to_string())
        );
        assert_eq!(normalize_video_codec(Some("   ")), None);
        assert_eq!(normalize_video_codec(None), None);
    }

    #[test]
    fn default_audio_args_strip_audio_track() {
        let (map_args, codec_args) = audio_stream_args(false);

        assert!(map_args.contains(&"-an"));
        assert!(!map_args.contains(&"0:a:0?"));
        assert!(!codec_args.contains(&"aac"));
    }

    #[test]
    fn enabled_audio_args_map_and_encode_aac() {
        let (map_args, codec_args) = audio_stream_args(true);

        assert!(map_args.contains(&"0:a:0?"));
        assert!(!map_args.contains(&"-an"));
        assert!(codec_args.windows(2).any(|pair| pair == ["-c:a", "aac"]));
    }

    #[tokio::test]
    async fn toggling_include_audio_replaces_same_key_without_evicting_other_streams() {
        let factory = FakeFactory::default();
        let pool = pool_with(&factory);
        let target = camera_key("camera-0", "sub");
        let others: Vec<StreamKey> = (1..MAX_POOL_STREAMS)
            .map(|index| camera_key(&format!("camera-{index}"), "sub"))
            .collect();

        let s1 = pool.preview(request(target.clone())).await.unwrap();
        assert!(!s1.audio_included);
        for key in &others {
            pool.preview(request(key.clone())).await.unwrap();
        }

        // 切換為含音訊：應只取代 camera-0，不淘汰其他既有暖流。
        let mut req_target_audio = request(target.clone());
        req_target_audio.include_audio = true;
        let s2 = pool.preview(req_target_audio).await.unwrap();
        assert!(s2.audio_included);
        assert!(!s2.reused);
        assert_ne!(s1.session_id, s2.session_id);
        assert_eq!(pool.len().await, MAX_POOL_STREAMS);
        assert_eq!(factory.stopped(), vec![target.clone()]);

        let keys = pool.keys().await;
        assert!(keys.contains(&target));
        for key in &others {
            assert!(keys.contains(key));
        }

        // 切回預設無音訊：應再度取代 camera-0，其餘暖流依然保留。
        let s3 = pool.preview(request(target.clone())).await.unwrap();
        assert!(!s3.audio_included);
        assert!(!s3.reused);
        assert_eq!(factory.stopped(), vec![target.clone(), target]);
        assert_eq!(pool.len().await, MAX_POOL_STREAMS);
    }
}
