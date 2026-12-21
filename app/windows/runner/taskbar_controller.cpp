#include "taskbar_controller.h"

#include <algorithm>
#include <array>
#include <cwchar>
#include <vector>

namespace {

enum class GlyphKind {
  kPrev,
  kPlay,
  kPause,
  kNext,
};

struct NormPt {
  double x;
  double y;
};

UINT QueryWindowDpi(HWND hwnd) {
  if (hwnd != nullptr && ::IsWindow(hwnd)) {
    const UINT dpi = ::GetDpiForWindow(hwnd);
    if (dpi > 0) {
      return dpi;
    }
  }
  return 96;
}

int QuerySmallIconSize(UINT dpi) {
  int metric = ::GetSystemMetricsForDpi(SM_CXSMICON, dpi);
  if (metric <= 0) {
    metric = ::MulDiv(16, static_cast<int>(dpi), 96);
  }
  return std::clamp(metric, 16, 64);
}

bool QuerySystemTaskbarLightTheme() {
  DWORD light_value = 0;
  DWORD value_size = sizeof(light_value);
  const LSTATUS status = ::RegGetValueW(
      HKEY_CURRENT_USER,
      L"Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize",
      L"SystemUsesLightTheme",
      RRF_RT_REG_DWORD,
      nullptr,
      &light_value,
      &value_size);
  return status == ERROR_SUCCESS && light_value != 0;
}

bool HitRect(double px, double py, double x0, double y0, double x1, double y1) {
  return px >= x0 && px <= x1 && py >= y0 && py <= y1;
}

double EdgeCross(NormPt p, NormPt a, NormPt b) {
  return (p.x - a.x) * (b.y - a.y) - (p.y - a.y) * (b.x - a.x);
}

bool HitTriangle(double px, double py, NormPt a, NormPt b, NormPt c) {
  const NormPt p{px, py};
  const double d1 = EdgeCross(p, a, b);
  const double d2 = EdgeCross(p, b, c);
  const double d3 = EdgeCross(p, c, a);
  const bool has_neg = (d1 < 0.0) || (d2 < 0.0) || (d3 < 0.0);
  const bool has_pos = (d1 > 0.0) || (d2 > 0.0) || (d3 > 0.0);
  return !(has_neg && has_pos);
}

bool HitGlyph(GlyphKind kind, double nx, double ny) {
  switch (kind) {
    case GlyphKind::kPrev:
      return HitRect(nx, ny, 0.16, 0.18, 0.29, 0.82) ||
             HitTriangle(nx, ny, NormPt{0.82, 0.18}, NormPt{0.82, 0.82},
                         NormPt{0.31, 0.50});
    case GlyphKind::kPlay:
      return HitTriangle(nx, ny, NormPt{0.26, 0.16}, NormPt{0.82, 0.50},
                         NormPt{0.26, 0.84});
    case GlyphKind::kPause:
      return HitRect(nx, ny, 0.22, 0.16, 0.42, 0.84) ||
             HitRect(nx, ny, 0.58, 0.16, 0.78, 0.84);
    case GlyphKind::kNext:
      return HitTriangle(nx, ny, NormPt{0.18, 0.18}, NormPt{0.69, 0.50},
                         NormPt{0.18, 0.82}) ||
             HitRect(nx, ny, 0.71, 0.18, 0.84, 0.82);
  }
  return false;
}

HICON CreateVectorGlyphIcon(GlyphKind kind, int size, bool light_taskbar) {
  if (size <= 0) {
    return nullptr;
  }

  BITMAPINFO bmi{};
  bmi.bmiHeader.biSize = sizeof(BITMAPINFOHEADER);
  bmi.bmiHeader.biWidth = size;
  bmi.bmiHeader.biHeight = -size;  // Top-down DIB
  bmi.bmiHeader.biPlanes = 1;
  bmi.bmiHeader.biBitCount = 32;
  bmi.bmiHeader.biCompression = BI_RGB;

  HDC screen_dc = ::GetDC(nullptr);
  if (screen_dc == nullptr) {
    return nullptr;
  }

  void* dib_bits = nullptr;
  HBITMAP color_bmp =
      ::CreateDIBSection(screen_dc, &bmi, DIB_RGB_COLORS, &dib_bits, nullptr, 0);
  if (color_bmp == nullptr || dib_bits == nullptr) {
    if (color_bmp != nullptr) {
      ::DeleteObject(color_bmp);
    }
    ::ReleaseDC(nullptr, screen_dc);
    return nullptr;
  }

  // #1C1C1E on light taskbar, #F5F5F7 on dark taskbar.
  const uint8_t fg_r = light_taskbar ? 0x1C : 0xF5;
  const uint8_t fg_g = light_taskbar ? 0x1C : 0xF5;
  const uint8_t fg_b = light_taskbar ? 0x1E : 0xF7;

  constexpr int kSubSamples = 4;
  constexpr int kTotalSamples = kSubSamples * kSubSamples;
  auto* pixels = static_cast<uint8_t*>(dib_bits);
  const double inv_size = 1.0 / static_cast<double>(size);

  for (int y = 0; y < size; ++y) {
    for (int x = 0; x < size; ++x) {
      int hits = 0;
      for (int sy = 0; sy < kSubSamples; ++sy) {
        const double ny =
            (static_cast<double>(y) + (static_cast<double>(sy) + 0.5) / 4.0) *
            inv_size;
        for (int sx = 0; sx < kSubSamples; ++sx) {
          const double nx =
              (static_cast<double>(x) + (static_cast<double>(sx) + 0.5) / 4.0) *
              inv_size;
          if (HitGlyph(kind, nx, ny)) {
            ++hits;
          }
        }
      }

      const size_t idx = static_cast<size_t>((y * size + x) * 4);
      if (hits == 0) {
        pixels[idx + 0] = 0;
        pixels[idx + 1] = 0;
        pixels[idx + 2] = 0;
        pixels[idx + 3] = 0;
      } else {
        const uint8_t alpha = static_cast<uint8_t>(
            (hits * 255 + (kTotalSamples / 2)) / kTotalSamples);
        pixels[idx + 0] = fg_b;
        pixels[idx + 1] = fg_g;
        pixels[idx + 2] = fg_r;
        pixels[idx + 3] = alpha;
      }
    }
  }

  const int mask_stride = ((size + 15) / 16) * 2;
  std::vector<uint8_t> mask_bits(static_cast<size_t>(mask_stride * size), 0);
  HBITMAP mask_bmp = ::CreateBitmap(size, size, 1, 1, mask_bits.data());

  HICON icon = nullptr;
  if (mask_bmp != nullptr) {
    ICONINFO ii{};
    ii.fIcon = TRUE;
    ii.hbmMask = mask_bmp;
    ii.hbmColor = color_bmp;
    icon = ::CreateIconIndirect(&ii);
    ::DeleteObject(mask_bmp);
  }

  ::DeleteObject(color_bmp);
  ::ReleaseDC(nullptr, screen_dc);
  return icon;
}

void CopyTooltip(WCHAR (&dest)[260], const wchar_t* src) {
  if (src == nullptr) {
    dest[0] = L'\0';
    return;
  }
  constexpr size_t kMaxChars = 259;
  size_t len = 0;
  while (len < kMaxChars && src[len] != L'\0') {
    ++len;
  }
  if (len > 0) {
    std::wmemcpy(dest, src, len);
  }
  dest[len] = L'\0';
}

}  // namespace

TaskbarController::TaskbarController()
    : taskbar_created_msg_(::RegisterWindowMessageW(L"TaskbarButtonCreated")) {}

TaskbarController::~TaskbarController() {
  Shutdown();
}

void TaskbarController::Initialize(HWND hwnd) {
  hwnd_ = hwnd;
  if (hwnd_ != nullptr && taskbar_created_msg_ != 0) {
    ::ChangeWindowMessageFilterEx(
        hwnd_, taskbar_created_msg_, MSGFLT_ALLOW, nullptr);
  }
}

void TaskbarController::Shutdown() {
  if (taskbar_list_ != nullptr) {
    taskbar_list_->Release();
    taskbar_list_ = nullptr;
  }
  DestroyIcons();
  buttons_added_ = false;
  hwnd_ = nullptr;
  last_icon_dpi_ = 0;
}

bool TaskbarController::IsTaskbarCreatedMessage(UINT message) const noexcept {
  return taskbar_created_msg_ != 0 && message == taskbar_created_msg_;
}

void TaskbarController::OnTaskbarButtonCreated(HWND hwnd) {
  if (hwnd == nullptr || !::IsWindow(hwnd)) {
    return;
  }
  hwnd_ = hwnd;
  if (taskbar_list_ != nullptr) {
    taskbar_list_->Release();
    taskbar_list_ = nullptr;
  }
  buttons_added_ = false;

  ITaskbarList3* raw_list = nullptr;
  const HRESULT hr = ::CoCreateInstance(
      CLSID_TaskbarList, nullptr, CLSCTX_INPROC_SERVER, IID_PPV_ARGS(&raw_list));
  if (FAILED(hr) || raw_list == nullptr) {
    return;
  }
  if (FAILED(raw_list->HrInit())) {
    raw_list->Release();
    return;
  }
  taskbar_list_ = raw_list;

  EnsureIconsForWindow(hwnd_, false);

  THUMBBUTTON buttons[3]{};
  BuildThumbButtons(buttons);
  const HRESULT add_hr = taskbar_list_->ThumbBarAddButtons(hwnd_, 3, buttons);
  if (SUCCEEDED(add_hr)) {
    buttons_added_ = true;
  } else {
    const HRESULT update_hr =
        taskbar_list_->ThumbBarUpdateButtons(hwnd_, 3, buttons);
    buttons_added_ = SUCCEEDED(update_hr);
  }

  ApplyProgress();
}

bool TaskbarController::HandleCommand(WPARAM wparam,
                                      std::string* out_action) const {
  if (HIWORD(wparam) != THBN_CLICKED) {
    return false;
  }
  std::string action;
  switch (LOWORD(wparam)) {
    case kThumbButtonPrev:
      action = "previous";
      break;
    case kThumbButtonPlayPause:
      action = "toggle_play_pause";
      break;
    case kThumbButtonNext:
      action = "next";
      break;
    default:
      return false;
  }
  if (out_action != nullptr) {
    *out_action = std::move(action);
  }
  return true;
}

void TaskbarController::SetPlayingState(bool is_playing) {
  if (is_playing_ == is_playing) {
    return;
  }
  is_playing_ = is_playing;
  if (taskbar_list_ == nullptr || !buttons_added_ || hwnd_ == nullptr ||
      !::IsWindow(hwnd_)) {
    return;
  }
  EnsureIconsForWindow(hwnd_, false);
  THUMBBUTTON play_pause_btn = BuildPlayPauseButton();
  taskbar_list_->ThumbBarUpdateButtons(hwnd_, 1, &play_pause_btn);
}

void TaskbarController::SetProgress(TaskbarProgressMode mode,
                                    ULONGLONG completed,
                                    ULONGLONG total) {
  progress_mode_ = mode;
  progress_completed_ = completed;
  progress_total_ = total;
  ApplyProgress();
}

void TaskbarController::RefreshIconsIfNeeded(HWND hwnd) {
  if (hwnd == nullptr || !::IsWindow(hwnd)) {
    return;
  }
  hwnd_ = hwnd;
  const UINT dpi = QueryWindowDpi(hwnd_);
  const bool light_taskbar = QuerySystemTaskbarLightTheme();
  if (icon_play_ != nullptr && dpi == last_icon_dpi_ &&
      light_taskbar == last_light_taskbar_) {
    return;
  }
  EnsureIconsForWindow(hwnd_, true);
  if (taskbar_list_ != nullptr && buttons_added_) {
    THUMBBUTTON buttons[3]{};
    BuildThumbButtons(buttons);
    taskbar_list_->ThumbBarUpdateButtons(hwnd_, 3, buttons);
  }
}

void TaskbarController::EnsureIconsForWindow(HWND hwnd, bool force_recreate) {
  const UINT dpi = QueryWindowDpi(hwnd);
  const bool light_taskbar = QuerySystemTaskbarLightTheme();
  if (!force_recreate && icon_prev_ != nullptr && icon_play_ != nullptr &&
      icon_pause_ != nullptr && icon_next_ != nullptr &&
      dpi == last_icon_dpi_ && light_taskbar == last_light_taskbar_) {
    return;
  }

  const int icon_size = QuerySmallIconSize(dpi);
  HICON next_prev = CreateVectorGlyphIcon(GlyphKind::kPrev, icon_size, light_taskbar);
  HICON next_play = CreateVectorGlyphIcon(GlyphKind::kPlay, icon_size, light_taskbar);
  HICON next_pause = CreateVectorGlyphIcon(GlyphKind::kPause, icon_size, light_taskbar);
  HICON next_next = CreateVectorGlyphIcon(GlyphKind::kNext, icon_size, light_taskbar);

  DestroyIcons();
  icon_prev_ = next_prev;
  icon_play_ = next_play;
  icon_pause_ = next_pause;
  icon_next_ = next_next;
  last_icon_dpi_ = dpi;
  last_light_taskbar_ = light_taskbar;
}

void TaskbarController::DestroyIcons() {
  if (icon_prev_ != nullptr) {
    ::DestroyIcon(icon_prev_);
    icon_prev_ = nullptr;
  }
  if (icon_play_ != nullptr) {
    ::DestroyIcon(icon_play_);
    icon_play_ = nullptr;
  }
  if (icon_pause_ != nullptr) {
    ::DestroyIcon(icon_pause_);
    icon_pause_ = nullptr;
  }
  if (icon_next_ != nullptr) {
    ::DestroyIcon(icon_next_);
    icon_next_ = nullptr;
  }
}

void TaskbarController::ApplyProgress() {
  if (taskbar_list_ == nullptr || hwnd_ == nullptr || !::IsWindow(hwnd_)) {
    return;
  }
  if (progress_mode_ == TaskbarProgressMode::kNone || progress_total_ == 0) {
    taskbar_list_->SetProgressState(hwnd_, TBPF_NOPROGRESS);
    return;
  }
  const ULONGLONG clamped_completed =
      std::min(progress_completed_, progress_total_);
  // SetProgressValue implicitly sets TBPF_NORMAL if currently TBPF_NOPROGRESS,
  // so SetProgressState must follow it to preserve TBPF_PAUSED (yellow).
  taskbar_list_->SetProgressValue(hwnd_, clamped_completed, progress_total_);
  const TBPFLAG flag = (progress_mode_ == TaskbarProgressMode::kPaused)
                           ? TBPF_PAUSED
                           : TBPF_NORMAL;
  taskbar_list_->SetProgressState(hwnd_, flag);
}

void TaskbarController::BuildThumbButtons(THUMBBUTTON (&buttons)[3]) const {
  buttons[0] = THUMBBUTTON{};
  buttons[0].dwMask = THB_ICON | THB_TOOLTIP | THB_FLAGS;
  buttons[0].iId = kThumbButtonPrev;
  buttons[0].hIcon = icon_prev_;
  buttons[0].dwFlags = THBF_ENABLED;
  CopyTooltip(buttons[0].szTip, L"\u4E0A\u4E00\u9996");

  buttons[1] = BuildPlayPauseButton();

  buttons[2] = THUMBBUTTON{};
  buttons[2].dwMask = THB_ICON | THB_TOOLTIP | THB_FLAGS;
  buttons[2].iId = kThumbButtonNext;
  buttons[2].hIcon = icon_next_;
  buttons[2].dwFlags = THBF_ENABLED;
  CopyTooltip(buttons[2].szTip, L"\u4E0B\u4E00\u9996");
}

THUMBBUTTON TaskbarController::BuildPlayPauseButton() const {
  THUMBBUTTON btn{};
  btn.dwMask = THB_ICON | THB_TOOLTIP | THB_FLAGS;
  btn.iId = kThumbButtonPlayPause;
  btn.hIcon = is_playing_ ? icon_pause_ : icon_play_;
  btn.dwFlags = THBF_ENABLED;
  CopyTooltip(btn.szTip, is_playing_ ? L"\u66AB\u505C" : L"\u64AD\u653E");
  return btn;
}
