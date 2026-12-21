#include "single_instance_ipc.h"

#include <windows.h>

#include <cstdio>
#include <cstring>
#include <string>
#include <vector>

namespace {

using LuminaIpcForwardFn = int (*)(const char* args_json,
                                  unsigned int timeout_ms,
                                  int retry_if_missing,
                                  int* out_exit_code,
                                  int* out_should_focus,
                                  char** out_stdout,
                                  char** out_stderr);
using LuminaStringFreeFn = void (*)(char* ptr);

void AppendJsonEscaped(std::string* out, const std::string& raw) {
  out->push_back('"');
  for (unsigned char ch : raw) {
    switch (ch) {
      case '"':
        out->append("\\\"");
        break;
      case '\\':
        out->append("\\\\");
        break;
      case '\b':
        out->append("\\b");
        break;
      case '\f':
        out->append("\\f");
        break;
      case '\n':
        out->append("\\n");
        break;
      case '\r':
        out->append("\\r");
        break;
      case '\t':
        out->append("\\t");
        break;
      default:
        if (ch < 0x20) {
          char buf[8] = {};
          std::snprintf(buf, sizeof(buf), "\\u%04x", static_cast<unsigned>(ch));
          out->append(buf);
        } else {
          out->push_back(static_cast<char>(ch));
        }
        break;
    }
  }
  out->push_back('"');
}

std::string EncodeJsonStringArray(const std::vector<std::string>& args) {
  std::string out = "[";
  for (size_t i = 0; i < args.size(); ++i) {
    if (i > 0) {
      out.push_back(',');
    }
    AppendJsonEscaped(&out, args[i]);
  }
  out.push_back(']');
  return out;
}

HMODULE LoadCoreFfiModule() {
  std::vector<wchar_t> exe_path(32768, L'\0');
  DWORD len = ::GetModuleFileNameW(
      nullptr, exe_path.data(), static_cast<DWORD>(exe_path.size()));
  if (len > 0 && len < exe_path.size()) {
    std::wstring dir(exe_path.data(), len);
    const size_t slash = dir.find_last_of(L"\\/");
    if (slash != std::wstring::npos) {
      std::wstring sibling = dir.substr(0, slash + 1) + L"core_ffi.dll";
      HMODULE mod = ::LoadLibraryW(sibling.c_str());
      if (mod != nullptr) {
        return mod;
      }
    }
  }
  return ::LoadLibraryW(L"core_ffi.dll");
}

void WriteConsoleOrFileUtf8(DWORD std_handle_id, const char* text) {
  if (text == nullptr || text[0] == '\0') {
    return;
  }
  HANDLE handle = ::GetStdHandle(std_handle_id);
  if (handle == nullptr || handle == INVALID_HANDLE_VALUE) {
    return;
  }

  const size_t utf8_len = std::strlen(text);
  if (::GetFileType(handle) == FILE_TYPE_CHAR) {
    const int wide_len = ::MultiByteToWideChar(
        CP_UTF8, 0, text, static_cast<int>(utf8_len), nullptr, 0);
    if (wide_len > 0) {
      std::wstring wide(static_cast<size_t>(wide_len), L'\0');
      const int converted = ::MultiByteToWideChar(
          CP_UTF8, 0, text, static_cast<int>(utf8_len), wide.data(), wide_len);
      if (converted > 0) {
        DWORD written = 0;
        ::WriteConsoleW(
            handle, wide.data(), static_cast<DWORD>(converted), &written,
            nullptr);
        return;
      }
    }
  }

  size_t offset = 0;
  while (offset < utf8_len) {
    const DWORD chunk = static_cast<DWORD>(
        (utf8_len - offset) > 65536 ? 65536 : (utf8_len - offset));
    DWORD written = 0;
    if (!::WriteFile(handle, text + offset, chunk, &written, nullptr) ||
        written == 0) {
      break;
    }
    offset += written;
  }
}

}  // namespace

SecondaryIpcResult ForwardSecondaryInstanceArgs(
    const std::vector<std::string>& args) {
  SecondaryIpcResult result{};
  HMODULE mod = LoadCoreFfiModule();
  if (mod == nullptr) {
    return result;
  }

  auto forward_fn = reinterpret_cast<LuminaIpcForwardFn>(
      ::GetProcAddress(mod, "lumina_ipc_forward_cli_args"));
  auto free_fn = reinterpret_cast<LuminaStringFreeFn>(
      ::GetProcAddress(mod, "lumina_string_free"));
  if (forward_fn == nullptr || free_fn == nullptr) {
    ::FreeLibrary(mod);
    return result;
  }

  const std::string args_json = EncodeJsonStringArray(args);
  int exit_code = 1;
  int should_focus = 0;
  char* out_stdout = nullptr;
  char* out_stderr = nullptr;

  const int rc = forward_fn(args_json.c_str(), 5000u, 1, &exit_code,
                            &should_focus, &out_stdout, &out_stderr);

  if (out_stdout != nullptr) {
    WriteConsoleOrFileUtf8(STD_OUTPUT_HANDLE, out_stdout);
    free_fn(out_stdout);
  }
  if (out_stderr != nullptr) {
    WriteConsoleOrFileUtf8(STD_ERROR_HANDLE, out_stderr);
    free_fn(out_stderr);
  }

  ::FreeLibrary(mod);
  if (rc == 0) {
    result.handled = true;
    result.exit_code = exit_code;
    result.should_focus = (should_focus != 0);
  }
  return result;
}
