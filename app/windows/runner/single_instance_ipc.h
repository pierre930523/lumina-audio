#ifndef RUNNER_SINGLE_INSTANCE_IPC_H_
#define RUNNER_SINGLE_INSTANCE_IPC_H_

#include <string>
#include <vector>

struct SecondaryIpcResult {
  bool handled = false;
  int exit_code = 0;
  bool should_focus = false;
};

// Forwards CLI or Explorer arguments from a secondary GUI instance to the active
// primary Lumina Audio instance over the Local Socket exposed by core_ffi.dll.
SecondaryIpcResult ForwardSecondaryInstanceArgs(
    const std::vector<std::string>& args);

#endif  // RUNNER_SINGLE_INSTANCE_IPC_H_
