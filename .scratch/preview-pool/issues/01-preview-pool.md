# 實作 3 路預覽池，H.264 copy／HEVC libx264，移除上次畫面

Status: ready-for-agent

## 問題

在 2–3 台攝影機間切換時，每次都要等 1.5–4.7 秒才看到即時畫面。上次畫面只是靜態 JPEG，沒有讓真畫面變快；預覽快取只省約 1.1 秒。使用者要最近 3 台保持連線，第 4 台才淘汰最久沒看的那台。

## 變更

- 後端改為最多 3 路的預覽池，池內切換直接重用既有 `preview_url`，不重啟 ffmpeg；池滿時以 LRU 淘汰。
- H.264 來源使用 `-c:v copy`；HEVC 來源使用 libx264 轉 H.264。
- 移除上次畫面：JPEG 擷取、poster UI、`get_camera_snapshot`、snapshot 暫存目錄與相關清理。
- 保留並擴充預覽快取（RTSP URI、音訊能力、來源 codec）。
- 停止預覽清空整個池；關閉 App 停止所有串流。
- 更新 GLOSSARY、README 與 ADR。

## 驗收條件

- [x] 池上限 3；A、B、C、A、D 後 B 被淘汰，A/C/D 保留。
- [x] 池內切換回傳 `reused = true`，不重啟 ffmpeg、不重新探測 ONVIF／音訊／codec。
- [x] H.264 來源的 ffmpeg 參數含 `-c:v copy`；HEVC 來源含 libx264 設定。
- [x] 第 4 台加入時，LRU 那路的 ffmpeg、HLS 伺服器與暫存目錄都停止。
- [x] 同一 key 重複預覽不會啟動第二個 ffmpeg。
- [ ] 停止預覽清空池；關閉 App 後 `ps` 沒有 orphan ffmpeg。
- [x] 上次畫面相關的程式、UI、文案、CSS、snapshot 指令與暫存目錄全部移除。
- [x] `cargo test` 通過；`pnpm --dir frontend build` 通過。
- [ ] 實機 smoke：10.1.6.50/51/52（H.264）與 10.1.6.132（HEVC）暖流切換 <1 秒；第 4 台淘汰正常；兩種 codec 都能在 WebKitGTK 播放。
- [x] GLOSSARY 新增「預覽池」、移除「上次畫面」；README 與 ADR 更新。

## 參考

- 規格：`../spec.md`

## Comments

- 2026-10-25：已實作 3 路預覽池（`StreamPool`，key 為 `(camera_id, stream_type)`，無 camera_id 時用 `(address:port, stream_type)`；單調序號 LRU；注入式 `StreamFactory`）、冷啟動 codec 偵測（H.264 `-c:v copy`、HEVC／其他 libx264）、預覽快取擴充 `videoCodec`、`PreviewSession.reused`／`video_codec`、`stop_stream` 與攝影機 invalidation。已移除 snapshot／poster 全链路。文件更新於 GLOSSARY、README、ADR-0001，新增 ADR-0002。
- 測試：`cargo test --manifest-path src-tauri/Cargo.toml` 20 passed（review 修正後）；`pnpm --dir frontend build`（vue-tsc + vite）通過。
- 後端實機 smoke（暫時整合測試，測完已刪除）：10.1.6.50/51/52 冷啟動 4.11／3.02／3.22 秒、codec 均為 `h264`；暖流切換 0.000 秒且 `reused = true`；10.1.6.132 冷啟動 1.62 秒、codec `hevc` 並以 libx264 啟動。A/B/C/A/D 序列後 B 被淘汰，A/C/D 保留；重啟被淘汰的 B 為冷啟動。`stop_all` 後輸出目錄 0 個、`ps` 無 ffmpeg／ffprobe。H.264 來源 profile 為 Baseline（640×480），HEVC 為 Main（704×576）。
- 尚未驗證：Tauri UI 的實際點擊、WebKitGTK 對 H.264 copy 的播放、關閉 App 的視窗流程。UI 待使用者手動 smoke；後端 `stop_all_sync` 已有單元測試。
- 2026-10-25（review 修正）：冷啟動改為短鎖查詢 + 獨立 `start_lock`，`lookup` 不再被 ffmpeg 啟動阻塞；新增 `warm_lookup_is_not_blocked_by_cold_start` 與 `cancellation_after_start_stops_resources_without_inserting`。前端新增 `previewAttachId` nonce，暖流回傳同一 URL 時仍會重新 attach。`delete_camera`／`update_camera_info` 在 `stop_camera` 前先 `cancellation.cancel()`，避免冷啟動在 stop 之後插入。
- 2026-10-25（獨立驗證）：`cargo test` 20 passed、`pnpm --dir frontend build` 通過、`git diff --check` 通過。UI 點擊、WebKitGTK H.264 copy 播放與關閉 App 的 orphan 檢查仍需手動 smoke。
