# ONVIF Viewer

一款基於 [Tauri](https://tauri.app/) 的跨平台桌面應用程式，用於探索、管理並即時預覽 ONVIF 相容 IP 攝影機串流。

## 功能簡介

- **攝影機自動探索**：透過 WS-Discovery 協議自動掃描區域網路上的 ONVIF 裝置，或手動輸入 IP 範圍進行掃描。
- **攝影機管理**：儲存多台攝影機的連線資訊（位址、ONVIF 連接埠、帳號密碼），並持久化於本地。
- **即時預覽**：取得 RTSP 串流 URI 並透過 HLS 代理轉換後在應用內播放，支援主、子串流切換。
- **連線診斷**：一鍵測試攝影機連線狀態，並取得詳細診斷報告以排除故障。
- **音訊支援**：預覽串流時可選擇是否啟用音訊。

### 預覽加速與頻寬

- 後端維持最多 3 路的預覽池，保留最近檢視的已啟動 HLS 串流。在池內切換攝影機時直接接上既有工作階段，不重啟 ffmpeg、不重新探測。
- 池滿且要開啟第 4 路時，先淘汰最久沒被檢視的那一路（LRU），因此攝影機連線數最多維持 3 路。
- 冷啟動會解析 ONVIF 串流位址、偵測音訊與來源 codec；同一執行期間的預覽快取（10 分鐘）會記住 RTSP URI、已確認的音訊能力與 codec，跳過重複探測。
- H.264 來源直接 `-c:v copy`，不重新編碼；HEVC 或其他來源轉成 H.264，以維持 WebView 可播放。音訊一律轉 AAC。
- 按「停止」或關閉 App 會清空整個預覽池，停止 ffmpeg、HLS 伺服器並移除暫存輸出；播放失敗只停止失敗的那一路。
- 暖流會持續佔用攝影機頻寬，直到被淘汰或停止預覽；3 路同時串流約為單路的 3 倍頻寬。

## 技術架構

| 層級     | 技術                                  |
| -------- | ------------------------------------- |
| 桌面框架 | [Tauri 2](https://tauri.app/)         |
| 前端     | Vue 3 + TypeScript + Vite + Vuetify 3 |
| 後端     | Rust（tokio、axum、oxvif）            |
| 狀態管理 | Pinia                                 |
| 串流播放 | hls.js                                |

## 前置需求

- [Node.js](https://nodejs.org/) >= 18
- [pnpm](https://pnpm.io/) >= 9
- [Rust](https://www.rust-lang.org/tools/install)（穩定版工具鏈）
- Tauri 系統相依套件（Linux 需要 WebKit2GTK）

### Linux 系統相依套件（以 Debian / Ubuntu 為例）

```bash
sudo apt update
sudo apt install -y \
  libwebkit2gtk-4.1-dev \
  libgtk-3-dev \
  libayatana-appindicator3-dev \
  librsvg2-dev \
  build-essential \
  curl \
  wget \
  file \
  libssl-dev \
  libxdo-dev \
  gstreamer1.0-libav \
  gstreamer1.0-plugins-bad \
  gstreamer1.0-plugins-ugly
```

> `gstreamer1.0-libav`、`gstreamer1.0-plugins-bad` 與 `gstreamer1.0-plugins-ugly`
> 是 H.264 預覽播放的必要解碼外掛。缺少時攝影機可以搜尋、檢測，但預覽會
> 一直停在「ESTABLISHING UPLINK」。

### Linux 系統相依套件（以 Arch Linux / EndeavourOS 為例）

```bash
sudo pacman -S --needed \
  base-devel \
  webkit2gtk-4.1 \
  gtk3 \
  openssl \
  openssl-3 \
  librsvg \
  patchelf \
  gst-libav \
  gst-plugins-base \
  gst-plugins-good \
  gst-plugins-bad \
  gst-plugins-ugly \
  ffmpeg
```

## 建置與執行

### 安裝相依套件

```bash
pnpm install
```

### 開發模式（熱重載）

```bash
pnpm tauri dev
```

### 正式建置

```bash
pnpm tauri build
```

若在 Arch Linux 本機建置 AppImage，建議使用以下指令（已內建 `NO_STRIP=true` 避免 `linuxdeploy` strip 相容性問題，以及 `PKG_CONFIG_PATH=/usr/lib/openssl-3/pkgconfig` 以相容系統 OpenSSL 4.x 環境）：

```bash
pnpm tauri:build:appimage
```

建置產物位於 `src-tauri/target/release/`，安裝包（`.deb` / `.AppImage` / NSIS）位於 `src-tauri/target/release/bundle/`。

## 專案結構

```
onvif-viewer/
├── frontend/          # Vue 3 前端原始碼
│   └── src/
│       ├── views/     # 頁面元件
│       ├── stores/    # Pinia 狀態管理
│       ├── types/     # TypeScript 型別定義
│       └── router/    # 路由設定
└── src-tauri/         # Rust 後端原始碼
    └── src/
        ├── camera.rs      # ONVIF 攝影機操作
        ├── commands.rs    # Tauri 指令（前後端橋接）
        ├── discovery.rs   # 攝影機探索邏輯
        ├── models.rs      # 資料模型
        ├── storage.rs     # 本地資料儲存
        └── stream.rs      # HLS 串流代理管理
```
