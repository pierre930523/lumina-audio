#ifndef RUNNER_TASKBAR_CONTROLLER_H_
#define RUNNER_TASKBAR_CONTROLLER_H_

#include <windows.h>
#include <shobjidl.h>

#include <cstdint>
#include <string>

enum class TaskbarProgressMode {
  kNone,
  kNormal,
  kPaused,
};

// Manages Windows 7+ taskbar thumbnail toolbar buttons and taskbar progress bar
// state via ITaskbarList3 using clean-room Win32/GDI APIs only.
class TaskbarController {
 public:
  static constexpr UINT kThumbButtonPrev = 3101;
  static constexpr UINT kThumbButtonPlayPause = 3102;
  static constexpr UINT kThumbButtonNext = 3103;

  TaskbarController();
  ~TaskbarController();

  TaskbarController(const TaskbarController&) = delete;
  TaskbarController& operator=(const TaskbarController&) = delete;

  void Initialize(HWND hwnd);
  void Shutdown();

  bool IsTaskbarCreatedMessage(UINT message) const noexcept;
  void OnTaskbarButtonCreated(HWND hwnd);
  bool HandleCommand(WPARAM wparam, std::string* out_action) const;

  void SetPlayingState(bool is_playing);
  void SetProgress(TaskbarProgressMode mode,
                   ULONGLONG completed,
                   ULONGLONG total);
  void RefreshIconsIfNeeded(HWND hwnd);

 private:
  void EnsureIconsForWindow(HWND hwnd, bool force_recreate);
  void DestroyIcons();
  void ApplyProgress();
  void BuildThumbButtons(THUMBBUTTON (&buttons)[3]) const;
  THUMBBUTTON BuildPlayPauseButton() const;

  UINT taskbar_created_msg_ = 0;
  HWND hwnd_ = nullptr;
  ITaskbarList3* taskbar_list_ = nullptr;
  bool buttons_added_ = false;
  bool is_playing_ = false;

  TaskbarProgressMode progress_mode_ = TaskbarProgressMode::kNone;
  ULONGLONG progress_completed_ = 0;
  ULONGLONG progress_total_ = 0;

  UINT last_icon_dpi_ = 0;
  bool last_light_taskbar_ = false;
  HICON icon_prev_ = nullptr;
  HICON icon_play_ = nullptr;
  HICON icon_pause_ = nullptr;
  HICON icon_next_ = nullptr;
};

#endif  // RUNNER_TASKBAR_CONTROLLER_H_
