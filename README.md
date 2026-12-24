<div align="center">

<img src="docs/assets/ovelo-icon.svg" alt="Ovelo Icon" width="96" />

# Ovelo

**專為發燒友打造的跨平台無損音樂播放器（原 Lumina Audio）**  
*Cross-Platform Audiophile Lossless Music Player for Windows & macOS — Powered by Rust 2024 & Flutter Desktop*

<p align="center">
  <a href="https://github.com/pierre930523/ovelo/releases/latest">
    <img src="https://img.shields.io/badge/release-v0.2.8-38BDF8.svg?style=for-the-badge&logo=github" alt="Latest Release" />
  </a>
  <img src="https://img.shields.io/badge/platform-Windows%2010%2F11%20x64%20%7C%20macOS%2012%2B-0078D6.svg?style=for-the-badge" alt="Platform" />
  <img src="https://img.shields.io/badge/audio-WASAPI%20Exclusive%20%7C%20ASIO%20%7C%20CoreAudio%20%7C%20DSD-10B981.svg?style=for-the-badge" alt="Audio Engine" />
  <img src="https://img.shields.io/badge/DSP-64--bit%20Float-A855F7.svg?style=for-the-badge" alt="64-bit DSP" />
  <img src="https://img.shields.io/badge/Streaming-5%20Platforms%20%2B%20DPAPI%20%2F%20Keychain-F59E0B.svg?style=for-the-badge" alt="Streaming" />
  <img src="https://img.shields.io/badge/license-MIT-64748B.svg?style=for-the-badge" alt="License" />
</p>

<p align="center">
  <img src="docs/assets/screenshot-home.png" alt="Ovelo Desktop Home — Liquid Glass UI" width="100%" />
</p>

<p align="center">
  <a href="https://github.com/pierre930523/ovelo/releases/latest"><strong>⬇️ 前往 Releases 下載</strong></a>
  &nbsp;•&nbsp;
  <a href="#-核心特色與技術亮點-key-features">核心特色</a>
  &nbsp;•&nbsp;
  <a href="#-視覺與架構導覽-visual--architecture-tour">圖文導覽</a>
  &nbsp;•&nbsp;
  <a href="#-建置與打包指南-build--packaging">建置與打包</a>
  &nbsp;•&nbsp;
  <a href="#-測試驗證矩陣-verification-matrix">驗證矩陣</a>
</p>

</div>

---

## 🌟 軟體簡介 (Overview)

**Ovelo**（原 **Lumina Audio**）是一款結合 **Bit-Perfect 硬體直出音訊核心**、**Roon 級第一層來源匯入層（Ingestion Layer）** 與 **60fps+ Liquid Glass 毛玻璃動態流體介面** 的跨平台桌面端無損音樂播放器，完整支援 **Windows 10/11 x64** 與 **macOS 12+（Apple Silicon / Intel）**：

- **Bit-Perfect 硬體音訊引擎（`Rust 2024`）**：採用無鎖環形緩衝區（`SpscRingBuffer`）與嚴格 **No-Alloc / No-Lock / No-I/O** 即時回調架構。Windows 端支援 **WASAPI Exclusive（獨佔模式）**、**Win64 Clean-Room COM ASIO** 與 **Native DSD / DoP v1.1**；macOS 端支援 **CoreAudio HAL / Hog Mode**（含純輸出串流篩選與真實裝置名稱查詢），完全繞過系統混音器。
- **錄音室級數位訊號處理（`64-bit Float DSP`）**：內建 10-Band ISO 參量等化器（PEQ）、AutoEQ 耳機頻響匯入、Bauer 雙耳聲學 Crossfeed、ReplayGain 2.0、響度正規化（Loudness Normalization）與 Lookahead 防削波限制器，並支援 **一鍵 Strict Bit-Perfect Bypass**。
- **第一層：來源匯入層（`Ingestion Layer`）**：雙軌檔案監控（OS 原生 `notify` + 750ms 防抖／NAS 增量輪詢與離線磁碟保護）、標籤無關音訊內容指紋（搬移／改名原地重連保留紀錄與收藏）、啟發式多碟分組與 `TocSignature`、異常隔離區（`SkippedFiles`）、`.ttml`／`.m3u8` 附屬資源與非破壞性 `metadata_overrides`（`UserEdit > CloudEnrichment > FileTag`）。
- **五大串流平台 + 自架 NAS 整合**：原生整合 **Qobuz**、**TIDAL**、**YouTube Music**（原生 Rust InnerTube + Up Next 面板解析與輕量化 `yt-dlp` / QuickJS 執行期）、**Deezer** 與 **Apple Music**，同時支援 **SMB / WebDAV / Jellyfin / OpenSubsonic**；憑證於 Windows 透過 **DPAPI**、macOS 透過 **Keychain（CryptoKit AES-GCM）** 安全加密保存。
- **跨平台智慧接播與聆聽生態**：具備 50 首 3 層指紋去重、藝人冷卻與跨平台高音質路由（`AutoplayController` / `CrossPlatformTrackRouter`）、**發行行事曆（Release Radar）**、**ListenBrainz Scrobbling（含離線補送佇列）**、**SponsorBlock 片段跳過**、**AI 音樂標記與過濾**，以及免金鑰 **LRCLIB** 開放式同步歌詞查詢與 SQLite 快取。
- **多房間音區與遠端控制**：內建 `Axum` HTTP REST + WebSocket 伺服器、mDNS 自動探索（`_lumina._tcp.local.`）、6 位數 PIN / QR 配對與多房間時鐘同步。

---

## 🖼️ 視覺與架構導覽 (Visual & Architecture Tour)

### 1. 沉浸式 Liquid Glass 播放介面與景深同步歌詞
<p align="center">
  <img src="docs/assets/screenshot-now-playing-lyrics.png" alt="Ovelo Now Playing with Synced Lyrics" width="100%" />
</p>

- **全視窗共享動態背景與 GLSL Shader**：透過 `AmbientDynamicBackground` 與自訂 Fragment Shaders（`liquid_glass.frag`、`mesh_fluid_bg.frag`）即時抽取封面主色調渲染流體漸層與條件式毛玻璃控制列。
- **原生雙平台視窗整合**：Windows 支援無邊框自訂標題列、系統匣（`NOTIFYICONDATAW`）與工作列縮圖控制；macOS 支援深色透明標題列、紅黃綠交通燈自動避讓與 `NSStatusItem` 選單列控制。
- **單實例「封面 ↔ 歌詞」切換**：支援內嵌、外掛 `.lrc` / `.ttml` 與 **LRCLIB 線上同步歌詞／SQLite 快取**，提供逐行與逐字高亮歌詞、時間偏移微調與即時音質資訊彈窗。

---

### 2. Bit-Perfect 硬體直出與 64-bit 浮點 DSP 訊號鏈
<table>
  <tr>
    <td width="50%">
      <img src="docs/assets/screenshot-signal-path.png" alt="Ovelo Signal Path Modal" width="100%" />
    </td>
    <td width="50%">
      <img src="docs/assets/screenshot-dsp.png" alt="Ovelo 64-bit Float DSP & 10-Band PEQ" width="100%" />
    </td>
  </tr>
</table>

- **透明 Signal Path 面板**：即時檢視「音源格式 → 解碼器 → 64-bit DSP 狀態 → 輸出驅動與硬體取樣率」完整路徑與音質等級徽章。
- **硬體取樣率自動協商**：自動偵測 USB DAC 真實支援取樣率（`44.1kHz ~ 768kHz`）、位元深度（`16/24/32-bit`）與 `DSD64 ~ DSD512`（Native / DoP）。
- **64-Band 即時頻譜視覺化**：具備 4 因子靜止保證，背景或最小化時自動關閉音訊 Tap，達到極低背景資源消耗。

---

### 3. 整合曲庫抽屜、五大串流平台與智慧探索
<p align="center">
  <img src="docs/assets/screenshot-more-menu.png" alt="Ovelo Library Drawer, Media & Streaming Services" width="100%" />
</p>

- **多模式安全登入與加密儲存**：Windows 支援內嵌 Win32 WebView2 自動攔截憑證 + DPAPI 加密；macOS 採用系統瀏覽器 OAuth / 本機 Chromium 偵測 + Keychain（CryptoKit AES-GCM）加密；所有憑證絕不寫入明文。
- **第一層來源匯入層與隔離區**：即時推送掃描進度（`library.scan_progress`）與異常清單（`SkippedFiles`，支援 Retry／Dismiss），搬移或改名自動以內容指紋原地重連，手動編輯走 `metadata_overrides`。
- **非阻塞串流狀態機與無限接播**：16ms 內樂觀 UI 更新、Generation ID + `CancelToken` 防死鎖切歌、剩餘 15 秒背景預解析下一首 URL，並結合 50 首去重與跨平台高音質路由。

---

## ✨ 核心特色與技術亮點 (Key Features)

| 功能領域 | 核心規格與實作細節 |
| :--- | :--- |
| **🎧 硬體音訊直出** | Windows **WASAPI Exclusive / Shared**、**Win64 COM ASIO**、macOS **CoreAudio HAL / Hog Mode**、**Native DSD / DoP v1.1** |
| **📂 第一層來源匯入層** | **`notify` + NAS 增量輪詢**、離線磁碟保護、內容指紋搬移重連、多碟合併 + `TocSignature`、`SkippedFiles` 隔離區、`.ttml` / `.m3u8` 附屬檔、非破壞性覆寫 |
| **🎛️ 64-bit 浮點 DSP** | **10-Band ISO PEQ**、**AutoEQ 匯入**、**Bauer Crossfeed**、**ReplayGain 2.0 + 響度正規化 + Lookahead Limiter**、**一鍵 Bypass** |
| **🌐 串流與自架 NAS** | **Qobuz**、**TIDAL**、**YouTube Music**（Rust InnerTube + Up Next 解析 + `yt-dlp`/QuickJS）、**Deezer**、**Apple Music**、**SMB / WebDAV / Jellyfin / OpenSubsonic** |
| **🧠 智慧聆聽生態** | **跨平台無限接播**、**發行行事曆（Release Radar）**、**ListenBrainz Scrobbling**、**SponsorBlock**、**AI 音樂標記與過濾** |
| **🎤 歌詞與視覺系統** | **LRCLIB** 免金鑰線上同步歌詞 + SQLite 快取、**GLSL Liquid Glass** 毛玻璃與深／淺雙主題、**Glide Inertia** 滑行慣性滾動、全域 **5 層 `Esc` 導覽** |
| **🌍 多房間與遠端** | `Axum` REST + WebSocket、mDNS（`_lumina._tcp.local.`）、6 位數 PIN / QR 配對、時鐘偏移／漂移同步 |
| **🔐 跨平台安全憑證** | Windows **DPAPI (`CryptProtectData`)**、macOS **Keychain + CryptoKit AES-GCM**、`ProcessGuard` 子行程生命週期隔離 |

---

## 🏛️ 系統架構 (System Architecture)

```mermaid
flowchart LR
  subgraph UI["Flutter Desktop UI (Liquid Glass & 3-Layer RepaintBoundary)"]
    Home["主頁推薦 / 發行行事曆 / 專輯與關係圖 / 曲庫 / 設定"]
    NowPlaying["沉浸式播放頁 (動態背景 / 封面 ↔ LRC-TTML 歌詞 / 64-Band FFT)"]
    MiniPlayer["底部毛玻璃控制列 & 5 層 Esc 全域導覽"]
    NativeHost["Windows (WebView2 / Tray / DPAPI) & macOS (Traffic Lights / Menu Bar / Keychain)"]
  end

  subgraph Bridge["Dart Services & C-ABI FFI / REST-WS"]
    Coordinator["StreamingPlaybackCoordinator & AutoplayController\n(Generation ID / 50首去重 / 跨平台路由 / Lazy URL)"]
    FFI["core_ffi (.dll / .dylib) + core-server\n(C-ABI catch_unwind / REST + WebSocket)"]
  end

  subgraph Core["Rust 2024 Core Workspace (Strict Layer 0 → 3 DAG)"]
    Ingestion["core-providers\n(Watcher / 指紋 / 多碟 TOC / 串流 / NAS / LRCLIB / Scrobble)"]
    DB["core-db\n(SQLite WAL + FTS5 / Migrations 0001..0014 / Keyring)"]
    Audio["core-audio\n(Symphonia / Opus / DSD / 64-bit DSP / WASAPI / ASIO / CoreAudio)"]
  end

  Home --> Coordinator
  NativeHost --> Coordinator
  NowPlaying --> FFI
  MiniPlayer --> FFI
  Coordinator --> FFI
  FFI --> Ingestion
  Ingestion --> DB
  FFI --> Audio
```

### 原始碼目錄結構 (Repository Layout)

```text
lumina-audio/
├── Cargo.toml                       # Rust Workspace (Edition 2024)
├── justfile                         # 跨平台任務入口 (Windows & macOS)
├── crates/
│   ├── core-types/                  # Layer 0：純領域 DTO、AudioFormat、SignalPath 與協定契約
│   ├── core-db/                     # Layer 1：SQLite WAL + FTS5 (Migrations 0001..0014) 與 OS Keyring
│   ├── core-audio/                  # Layer 1：PCM/DSD 解碼、64-bit DSP、WASAPI/ASIO/CoreAudio、FFT、WakeLock
│   ├── core-providers/              # Layer 2：匯入管線、5 大串流、InnerTube、SMB/WebDAV/Jellyfin/Subsonic、LRCLIB、Scrobble、ProcessGuard
│   ├── core-server/                 # Layer 3：Axum REST + `/api/v1/ws`、mDNS、PIN/QR 配對與多房間音區
│   └── core-ffi/                    # Layer 3：C-ABI 橋接庫 (`core_ffi.dll` / `libcore_ffi.dylib`) 與 `lumina` CLI
├── app/                             # Flutter 跨平台桌面應用程式
│   ├── lib/
│   │   ├── models/                  # Strongly typed DTOs
│   │   ├── services/                # AudioService (FFI/Server/Mock)、PlatformEnv、Streaming、Autoplay、Release Radar、SponsorBlock
│   │   ├── shaders/                 # GLSL Fragment Shaders (`liquid_glass.frag`, `mesh_fluid_bg.frag`)
│   │   └── ui/                      # Liquid Glass 介面、設定面板、響度正規化與主導覽殼層
│   ├── macos/Runner/                # macOS 無邊框深色視窗、選單列、`lumina/window` 通道、Keychain AES-GCM 與 AppIcon
│   ├── windows/runner/              # Windows Win32 視窗、系統匣、工作列、DPAPI 與 WebView2 授權視窗
│   └── test/                        # 單元、Widget、跨平台適配、UI 隔離與回歸測試
├── docs/assets/                     # Ovelo 主向量圖示 (`ovelo-icon.svg`) 與實機畫面截圖 (PNG)
├── installer/lumina_setup.nsi       # NSIS Modern UI 2 Windows 安裝包腳本
└── scripts/
    ├── check_ffi_symbols.py         # Dart ↔ Rust `lumina_*` FFI 符號一致性檢查
    ├── prepare_release_deps.ps1     # Windows vendor 依賴準備腳本
    ├── build_release.ps1            # Windows Release 打包與驗證腳本
    ├── prepare_release_deps_macos.sh # macOS vendor 依賴準備腳本 (`yt-dlp`, `deno`, 授權檔)
    └── build_release_macos.sh       # macOS `.app` / `.dmg` 打包、`@rpath` 嵌入與簽章腳本
```

> **資料相容性說明**：品牌名稱已升級為 **Ovelo**，為確保既有使用者音樂庫與配對設定平滑延續，本機資料目錄（`LuminaAudio`）、Keychain service、`_lumina._tcp` mDNS、`lumina_*` FFI 符號與內部執行檔名 `lumina_app` 維持相容保留。

---

## 🚀 建置與打包指南 (Build & Packaging)

### Windows 10 / 11 (x64)
必備環境：Rust (`stable-x86_64-pc-windows-msvc`)、Flutter SDK `3.14+`、Visual Studio 2022（C++ 桌面開發）、NSIS `3.x`。

```powershell
# 1. 編譯 Release Rust FFI 核心並組裝 Windows Release 目錄
cargo build --release -p core-ffi
powershell -ExecutionPolicy Bypass -File scripts\build_release.ps1 -SkipPrepareDeps

# 2. 使用 NSIS 封裝安裝包（產出 dist\Ovelo-Setup-v0.2.7.exe）
makensis installer\lumina_setup.nsi
```

### macOS 12+ (Apple Silicon / Intel)
必備環境：Xcode 與 Xcode Command Line Tools、Rust Toolchain、Flutter SDK `3.14+`。

```bash
# 1. 準備 macOS 串流執行期依賴（yt-dlp_macos + deno + 授權檔）
just deps-prepare-mac

# 2. 開發模式啟動測試（驗證 CoreAudio 與 Liquid Glass 視窗）
just flutter-run-mac

# 3. 打包正式版 .app 與 .dmg（產出 app/build/macos/Ovelo-macOS.dmg）
bash scripts/build_release_macos.sh --dmg

# 如需 Apple Silicon + Intel 通用版（Universal Binary）：
bash scripts/build_release_macos.sh --universal --dmg
```

---

## 🧪 測試驗證矩陣 (Verification Matrix)

可隨時透過 `just verify-all` 或下列指令執行驗證：

| 驗證項目 | 執行指令 | 目的 |
| :--- | :--- | :--- |
| **Rust 格式與靜態檢查** | `just fmt-check` / `just rust-lint` | `cargo fmt --all -- --check` 與 `clippy -D warnings` |
| **Crate DAG 架構紅線** | `just rust-dag` | 確保 `core-audio` 不依賴 `core-db`/`sqlx` 等分層邊界 |
| **FFI 符號一致性** | `just ffi-check` | 驗證 Dart 端所有 `lumina_*` 綁定皆存在於 `core-ffi` |
| **Rust 測試** | `just rust-test` | 執行全 workspace 單元與整合測試 |
| **Flutter 靜態分析** | `just flutter-analyze` | 確認 Dart 0 warnings / errors |
| **Flutter 測試** | `just flutter-test` | 包含 UI 隔離、跨平台適配、播放狀態機與回歸測試 |

---

## 📄 授權條款 (License)

本專案採用 **MIT License** 開源授權，歡迎音響發燒友與開發者共同交流與貢獻！
