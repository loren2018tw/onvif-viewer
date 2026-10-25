# 3 路預覽池與移除上次畫面

## Problem Statement

使用者在 2–3 台攝影機之間切換時，每次都要等 1.5–4.7 秒才看到即時畫面。上一次改版加的「上次畫面」只是先顯示一張靜態 JPEG，讓等待看起來短一點，並沒有讓真正的攝影機畫面變快；預覽快取也只省約 1.1 秒（其中約 1 秒是音訊探測），對切換體感幫助有限。

實測 H.264 攝影機（10.1.6.50/51/52）冷啟動要 3.6–4.7 秒，HEVC 攝影機（10.1.6.132）約 1.5 秒；成本主要在 ffmpeg/RTSP 啟動，不在 ONVIF。使用者要的是：最近看過的 2–3 台保持連線，切換回去時直接接上既有串流；切到第 4 台時才淘汰最久沒看的那台。靜態上次畫面不要了，因為它會讓人誤以為已經連上，而且現在有更好的做法。

## Solution

- 後端維護一個最多 3 路的「預覽池」：保留最近檢視的 3 路已啟動 HLS 串流。池內切換直接回傳既有 `preview_url`，不重啟 ffmpeg。
- 池滿時，切到第 4 台先淘汰最久沒被檢視的那一路（LRU），再啟動新的一路；攝影機連線數維持最多 3。
- H.264 來源直接 `-c:v copy`，不重新編碼；HEVC 來源用 libx264 轉成 H.264，維持 WebView 可播放。
- 移除上次畫面：不再擷取 JPEG、不再有 poster UI、不再有 `get_camera_snapshot` 與 snapshot 暫存目錄。
- 保留預覽快取（RTSP URI、已確認的音訊能力、來源 codec），供冷啟動與被淘汰後重啟使用。
- 停止預覽清空整個池；關閉 App 停止所有串流。

## User Stories

1. 作為一個會在多台攝影機間切換的使用者，我希望最近看過的 3 台保持連線，這樣切換回去時可以直接看到即時畫面，不用再等 3–4 秒。
2. 作為一個會在多台攝影機間切換的使用者，我希望切到第 4 台時只淘汰最久沒看的那台，這樣池不會無限成長，攝影機連線數也維持在 3。
3. 作為一個使用者，我希望池內的攝影機切換時不要重啟 ffmpeg，這樣切換才能真的變快。
4. 作為一個使用者，我希望 H.264 攝影機直接沿用原始串流、不重新編碼，這樣 CPU 較低、畫質也不會被二次壓縮。
5. 作為一個使用者，我希望 HEVC 攝影機被轉成 H.264，這樣 WebView 才能播放。
6. 作為一個使用者，我不希望再看到靜態的「上次畫面」假裝是即時畫面；連線完成前顯示明確的載入狀態就好。
7. 作為一個使用者，我希望第一次選一台冷啟動攝影機時看到清楚的載入提示，這樣我知道它正在連線，而不是畫面壞了。
8. 作為一個使用者，我希望池內切換時使用既有的預覽工作階段，這樣播放器可以立刻接上。
9. 作為一個使用者，我希望預覽快取仍然記得 RTSP URI、音訊能力與來源 codec，這樣被淘汰的攝影機重新啟動時可以跳過重複探測。
10. 作為一個使用者，我希望池的大小是 3，這樣 2–3 台的切換流程都被涵蓋，又不會佔用太多頻寬。
11. 作為一個使用者，我希望 LRU 是以「最後一次檢視」為準，而不是以啟動時間為準。
12. 作為一個使用者，我希望被淘汰的攝影機立刻停止 ffmpeg、HLS 伺服器與暫存目錄，不要留下背景連線。
13. 作為一個使用者，我希望切回已被淘汰的攝影機時，它會重新冷啟動，而不是回傳一個已停止的舊網址。
14. 作為一個使用者，我希望停止預覽時整個池都停止，不要有 3 台攝影機繼續在背景佔用頻寬。
15. 作為一個使用者，我希望關閉 App 時所有池內串流都停止，不要留下 orphan ffmpeg。
16. 作為一個使用者，我希望主碼流與副碼流被視為不同的池項目，切換碼流時不會誤用另一種串流。
17. 作為一個使用者，我希望同一台攝影機重複按預覽時只會有一個串流，不會重複啟動 ffmpeg。
18. 作為一個使用者，我希望某一台攝影機啟動失敗時，池裡其他攝影機不受影響，而且我看得到錯誤訊息。
19. 作為一個使用者，我希望刪除或編輯攝影機時，該攝影機的暖流會被停止，不會繼續連到舊位址。
20. 作為一個使用者，我希望播放失敗時只停止失敗的那一路，不要清空整個池。
21. 作為一個使用者，我希望現有的攝影機清單、篩選、自動預覽與主/副碼流選擇流程維持不變。
22. 作為一個使用者，我希望池內切換不要重新做 ONVIF 查詢、音訊探測或 codec 探測，這樣切換才能維持在 1 秒內。
23. 作為一個使用者，我希望 H.264 copy 的畫面在 WebKitGTK 上能正常播放；如果某台攝影機的 profile 不相容，我寧可那台退回轉碼，也不要看到黑畫面。
24. 作為一個使用者，我希望診斷資訊能看出這次預覽是「暖流重用」還是「冷啟動」，這樣我才能確認池有在運作。
25. 作為一個使用者，我希望停止預覽後再按預覽時，是重新建立池，而不是沿用已停止的串流。
26. 作為一個使用者，我希望池最多只佔用 3 個攝影機連線，避免 NVR 或攝影機的連線數上限被吃滿。
27. 作為一個使用者，我希望移除上次畫面後，系統暫存區不再累積 JPEG 或 snapshot 目錄。
28. 作為一個使用者，我希望 App 的預覽載入文字不再提到「上次畫面」，避免混淆。
29. 作為一個使用者，我希望切換攝影機時，舊的播放器先卸載、新的播放器再接上既有暖流，不要兩個播放器同時解碼。
30. 作為一個使用者，我希望 3 路同時執行時的 CPU 與頻寬是可接受的；如果機器撐不住，我寧可把池降到 2 路，而不是讓整個 App 卡住。

## Implementation Decisions

### 預覽池

- 以 `StreamPool` 取代目前的單一 `StreamManager`。池最多容納 3 路 `WarmStream`，以 `(camera_id, stream_type)` 為 key；沒有 `camera_id` 的臨時預覽以 `(address:port, stream_type)` 作為 key。
- `WarmStream` 保存：攝影機 id、碼流類型、RTSP URI、來源 codec、`has_audio: Option<bool>`、ffmpeg child、HLS 伺服器 shutdown handle、輸出目錄、最後檢視序號。
- LRU 使用單調遞增的序號，不使用 wall-clock；每次 `preview` 命中或新增都更新序號。池滿且目標是冷啟動時，先停止序號最小的一路，再啟動新的。
- `preview` 的行為：
  - key 已在池內：更新 LRU 序號，直接回傳既有工作階段，`reused = true`；不呼叫 ONVIF、不探測音訊、不啟動 ffmpeg。
  - key 不在池內：解析 RTSP URI、音訊能力與來源 codec（優先使用前端提示／預覽快取），必要時淘汰 LRU，啟動新的 ffmpeg 與 HLS 伺服器，加入池，回傳 `reused = false`。
- 同一個 key 的重複請求不得啟動第二個 ffmpeg；池內查找必須先於任何網路探測。
- 冷啟動失敗時，該次啟動的 ffmpeg／HLS／暫存目錄必須清掉，池內其他項目保持不變，錯誤回傳給前端。
- `stop_all` 停止池內所有串流並清空池；`stop_stream(camera_id, stream_type)` 只停止指定的一路，供播放失敗或刪除/編輯攝影機使用。
- App 關閉時以同步版本停止所有串流（kill ffmpeg、送 HLS shutdown、移除暫存目錄），不留下 orphan ffmpeg。
- HLS 伺服器維持「每一路一個」的現有模型，各自使用隨機埠與 session id；淘汰或停止時送 shutdown 並移除輸出目錄。

### 來源 codec 與 ffmpeg 參數

- 冷啟動時用 `ffprobe` 取得第一個視訊流的 `codec_name`；`h264` 歸類為 H.264，`hevc` 歸類為 HEVC，其他或探測失敗則歸類為「其他」。
- H.264：`-c:v copy`，不重新編碼；音訊仍轉 AAC；HLS 參數維持現有的 `-hls_time 1 -hls_list_size 3 -hls_flags delete_segments+append_list+independent_segments+omit_endlist`。copy 的 segment 長度會跟隨攝影機 keyframe，不強制 1 秒。
- HEVC／其他：沿用目前的 libx264 設定（`-preset ultrafast -tune zerolatency -pix_fmt yuv420p -g 30 -sc_threshold 0`）。
- 不重新引入低延遲 probe（`-probesize`、`-analyzeduration 0`、`-fflags nobuffer`、`-flags low_delay`）；ADR-0001 的決定維持有效。
- 第一版不自動偵測「H.264 copy 在 WebKitGTK 播不動」；若實機 smoke 發現某台攝影機的 profile 不相容，先以手動方式將該台退回 libx264，並在後續 ticket 加入自動 fallback。

### 預覽快取

- 預覽快取仍是本次執行期間的記憶體快取，key 為 `(camera_id, stream_type)`，TTL 10 分鐘。
- 快取欄位擴充為：RTSP URI、`hasAudio: boolean | null`、`videoCodec: string | null`、`cachedAt`。
- 只有成功取得的音訊能力才可作為提示；`null` 代表未知，下次冷啟動要重新探測。codec 探測失敗也存 `null`，下次重新探測。
- 攝影機編輯或刪除時，前端清除該攝影機的快取，後端同時停止該攝影機在池內的所有暖流。
- 預覽快取只記住連線資訊，不保留視訊串流；保留串流是預覽池的責任。兩者在詞彙表與文件中要分開描述。

### 指令與前端流程

- `start_preview` 新增 `videoCodec: Option<String>` 提示，回傳的 `PreviewSession` 新增 `reused: bool`；`has_audio` 維持 `Option<bool>`。
- `stop_preview` 語意改為「停止整個池」；新增 `stop_stream` 供播放失敗時只停止指定的一路。
- 切換攝影機時，前端不再先呼叫 `stop_preview`；直接呼叫 `start_preview`，由後端決定是暖流重用或冷啟動。舊播放器先 destroy，新播放器接上回傳的 `preview_url`。
- 關閉自動預覽時選台，只 destroy 播放器，不清空池；使用者按「預覽」時再重用暖流。
- 「停止」按鈕與 `onBeforeUnmount` 仍呼叫 `stop_preview`，清空整個池。
- `failPreviewPlayback` 改呼叫 `stop_stream`，只停止失敗的那一路，不清空其他暖流。
- 播放器載入狀態只顯示 spinner 與「正在連線攝影機…」；移除所有 poster、`LAST FRAME`、`顯示上次畫面…` 相關文案與 CSS。

### 移除上次畫面

- 移除後端的 snapshot 路徑、snapshot 目錄建立/清理、JPEG 擷取、`get_camera_snapshot` 指令，以及刪除/編輯攝影機時的 snapshot 清理。
- 移除前端的 `previewPoster`、`posterCache`、`loadCachedSnapshot`、`showCachedFrame`、poster `<img>`、`cx-static-*` 樣式與相關文案。
- 移除只為 poster 加入的 `crossorigin` 屬性（若確認與播放無關）。
- `stop` 不再需要同步或非同步的 snapshot 工作；停止流程只處理 ffmpeg、HLS 伺服器與輸出目錄。
- 系統暫存區不再有 `onvif-viewer-snapshots` 目錄；啟動時不需要清除舊 snapshot。

### 文件

- `GLOSSARY.md` 新增「預覽池（Preview Pool）」，移除「上次畫面（Last Frame）」，並把「預覽快取」定義為只記住連線資訊、不保留視訊串流。
- 新增 ADR 記錄「3 路預覽池、LRU、H.264 copy／HEVC libx264、移除上次畫面」的取捨；ADR-0001 中「上次畫面負責加速」的描述由新 ADR 取代。
- README 的「預覽加速與頻寬」改為描述預覽池、3 路上限、LRU 與停止/關閉行為；移除上次畫面段落。

## Testing Decisions

- 測試只驗證外部行為，不驗證私有實作細節。好的測試會問：「給定一連串選台，池啟動/停止/重用了哪些串流？」以及「給定來源 codec，ffmpeg 參數是 copy 還是 libx264？」
- **StreamPool + fake StreamFactory**：池接受一個可注入的 stream factory；測試用 fake 記錄 start/stop、回傳假的 `WarmStream` 與 URL，不連真相機、不跑 ffmpeg。涵蓋：
  - 同一 key 連續預覽兩次：只 start 一次，第二次 `reused = true`。
  - A、B、C、A、D：D 加入時淘汰 B（最久沒檢視），A/C/D 保留。
  - 池上限永遠是 3；每次淘汰都對應一次 stop。
  - `stop_all` 停止所有項目並清空池；之後預覽會重新 start。
  - 冷啟動失敗：池大小與其他項目不變，錯誤往外傳。
  - `(camera_id, stream_type)` 不同 key 不會互相重用；同攝影機主/副碼流是兩個項目。
  - 刪除/編輯攝影機的 invalidation 會停止該攝影機的所有暖流。
- **codec → ffmpeg 參數的純函式**：H.264 產生 `-c:v copy` 且不含 libx264；HEVC 產生 libx264 設定且不含 copy；未知 codec 走 libx264 fallback。
- 既有的 `commands::tests::newest_generation_wins` 與 `storage::tests::sorts_by_numeric_ipv4_then_port` 保留；snapshot 路徑測試隨功能移除。
- 前端不引入新的測試框架；以 `pnpm --dir frontend build`（vue-tsc）與實機 smoke 驗證。前端的改動主要是刪除 poster 與調整切換流程，沒有需要獨立單元測試的新邏輯。
- 實機 smoke（4 台攝影機）：
  - 10.1.6.50、10.1.6.51、10.1.6.52（H.264）依序選取，三路都進入池；在池內切換應在 1 秒內出畫面，且 log／診斷顯示 `reused = true`。
  - 選 10.1.6.132（HEVC）作為第 4 台；確認最久沒看的 H.264 那路被停止（ffmpeg、HLS、暫存目錄），132 以 libx264 啟動。
  - 切回被淘汰的攝影機，確認是冷啟動而不是接到已停止的舊網址。
  - 按「停止」後 `ps` 不再有 ffmpeg；關閉 App 後也不留 orphan ffmpeg。
  - H.264 copy 與 HEVC 轉碼在 WebKitGTK 都能正常播放；若 copy 某台不行，記錄該台的 profile 並退回 libx264。
  - 確認系統暫存區沒有 snapshot JPEG／`onvif-viewer-snapshots` 目錄。
- Prior art：本 repo 目前以 Rust 單元測試為主（`commands` 的 generation token、`storage` 的排序），沒有 ffmpeg／攝影機整合測試；預覽池的 fake factory 是最高且唯一的測試縫合點。

## Out of Scope

- VAAPI／QSV 硬體加速。
- `-g`、`-hls_time`、`-hls_init_time` 等參數微調。
- 依 CPU 自動調整池大小或動態降級。
- App 啟動時預熱 3 台，或滑鼠懸停時預熱。
- 將池狀態持久化到下次啟動。
- 前端測試框架（Vitest／Playwright）。
- H.264 copy 播放不相容時的自動 libx264 fallback；第一版先手動處理。
- NVR／攝影機連線數上限的自動偵測與池大小調整；第一版固定 3 路，必要時手動改成 2 路。
- 多視窗同時預覽。
- 移除預覽快取（RTSP URI／音訊／codec）；它仍然保留。
- 攝影機探索、清單、篩選、排序與診斷報告的其他改動。

## Further Notes

- 實測（這台 i3-7100、4 執行緒、ffmpeg 8.0.1）：
  - H.264 攝影機冷啟動 3.6–4.7 秒；HEVC 攝影機 1.5 秒。
  - 3 路 H.264 copy 約 41% 單核 CPU、~2.6 Mbps；2 路 copy + 1 路 HEVC libx264 約 56% 單核、~3.8 Mbps；3 路 HEVC libx264 約 132% 單核（估算）。
  - 暖流 attach 後端約 0.1–0.2 秒；加上 hls.js/WebKitGTK 約 0.3–0.8 秒。
- 這個方案是唯一能讓慢啟動 H.264 攝影機從 3.8 秒降到 1 秒內的選項；單獨的快取（1.1 秒）或參數微調（0.44 秒）都不符使用者的 1–2 秒門檻。
- 3 路同時串流會讓攝影機頻寬變成 3 倍；使用者已明確接受這個取捨。若 NVR 連線數不足，池大小 3 可能失敗，第一版以錯誤訊息處理，之後再考慮 2 路或可設定。
- H.264 copy 的輸出 profile 是攝影機原始的 H.264（可能 High/Main），需要在 WebKitGTK 實測；目前 app 的轉碼輸出是 Constrained Baseline。
- 池的「停止」語意是清空整個池；如果使用者希望停止後仍保留暖流，這是另一個產品決策，不在本 spec。
