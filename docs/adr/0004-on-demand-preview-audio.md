# 預覽預設使用純視訊單軌，音訊改為按需啟用

## 背景

在 Linux（WebKitGTK 2.54.x + GStreamer 1.28.x）環境開啟自動預覽並於多台攝影機間切換時，`WebKitWebProcess` 會不定時卡死無反應，並於終端輸出 `Sticky event misordering, got 'caps' before 'stream-start'`（`<avdec_aacN:sink>` / `<multiqueueN:src_0>`）。透過 12 組單變數隔離實驗（各跑 40～60 次快切），已排除 `<video>` DOM 重建、`hls.js` Worker、`video.load()`、VA-API 硬解、DMABuf renderer、fMP4 vs MPEG-TS、`avdec_aac` vs `faad` 與 `pipewiresink` 等變數——凡含音訊軌的雙軌 HLS 皆會重現死鎖，而移除音訊軌的純視訊單軌（`-an`）在 40 次與 60 次高壓切換下 4/4（100%）穩定通過且無任何 GStreamer 警告。

## 決定

- 預覽暖流預設以 `-map 0:v:0 -an` 產出純視訊單軌 HLS，確保「已儲存攝影機」之間預設靜音來回切換時不會觸發 WebKitGTK 雙軌 MSE 死鎖。
- 僅當使用者主動開啟前端「播放聲音」開關時，才傳遞 `include_audio = true` 重啟該攝影機的含 AAC 音訊 HLS 串流（`-map 0:v:0 -map 0:a:0? -c:a aac -ar 48000 -b:a 128k`）。
- 切換到其他攝影機時維持預設靜音（`include_audio = false`）；同一個 `StreamKey` 若前後 `include_audio` 不一致，預覽池會先淘汰該路舊暖流再啟動新串流，不誤淘汰池內其他攝影機。

## 考慮過的選項

- **維持所有暖流預設一律混流 AAC 音訊**：無論前端是否靜音都建立視訊＋音訊雙軌 MSE，已證實會在 WebKitGTK + GStreamer 下於切換時死鎖。
- **停用音訊功能（永遠 `-an`）**：雖能消除卡死，但會移除既有「播放聲音」功能；採按需啟用可在預設穩定性與音訊功能之間取得平衡。
- **改用 fMP4 或停用 `hls.js` Worker／VA 硬解／DMABuf**：經單變數實測皆仍會卡死，無法根治問題。

## 後果

- 切入任何攝影機預設為純視訊單軌，第一次手動開啟「播放聲音」時會觸發該路以含音訊模式重建 HLS（因預覽快取已保留 RTSP URI 與來源 codec，無須重做 ONVIF／ffprobe 探測）。
- 日後不可將預設預覽改回無條件 `-map 0:a:0?`，除非先在目標 WebKitGTK / GStreamer 版本上通過高頻雙軌切換重現測試。
