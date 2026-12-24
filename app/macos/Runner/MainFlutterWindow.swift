import Cocoa
import CryptoKit
import FlutterMacOS
import Security

class MainFlutterWindow: NSWindow, NSWindowDelegate {
  private static let keychainService = "com.lumina.audio.credentials"
  private static let keychainAccount = "master_key"

  private var windowChannel: FlutterMethodChannel?
  private var statusItem: NSStatusItem?
  private var trayNowPlayingItem: NSMenuItem?
  private var trayPlayPauseItem: NSMenuItem?

  private var preventClose = false
  private var lastZoomedState = false
  var isHiddenToTray = false

  override func awakeFromNib() {
    let flutterViewController = FlutterViewController()
    let initialFrame = self.frame
    self.contentViewController = flutterViewController

    // Frameless dark Liquid Glass window chrome matching LuminaTokens.canvasBg (#141518).
    self.titleVisibility = .hidden
    self.titlebarAppearsTransparent = true
    self.styleMask.insert(.fullSizeContentView)
    self.isMovableByWindowBackground = false
    self.backgroundColor = NSColor(srgbRed: 0.078, green: 0.082, blue: 0.094, alpha: 1.0)
    self.appearance = NSAppearance(named: .darkAqua)
    self.minSize = NSSize(width: 960, height: 640)

    var targetFrame = initialFrame
    if targetFrame.width < 1280 || targetFrame.height < 800 {
      targetFrame.size.width = max(targetFrame.size.width, 1280)
      targetFrame.size.height = max(targetFrame.size.height, 800)
      self.setFrame(targetFrame, display: true)
      self.center()
    } else {
      self.setFrame(targetFrame, display: true)
    }

    self.lastZoomedState = self.isZoomed
    self.delegate = self

    RegisterGeneratedPlugins(registry: flutterViewController)
    installWindowChannel(messenger: flutterViewController.engine.binaryMessenger)

    super.awakeFromNib()
  }

  private func installWindowChannel(messenger: FlutterBinaryMessenger) {
    let channel = FlutterMethodChannel(name: "lumina/window", binaryMessenger: messenger)
    self.windowChannel = channel

    channel.setMethodCallHandler { [weak self] call, result in
      guard let self = self else {
        result(nil)
        return
      }
      self.handleMethodCall(call, result: result)
    }
  }

  private func handleMethodCall(_ call: FlutterMethodCall, result: @escaping FlutterResult) {
    switch call.method {
    case "minimize":
      self.miniaturize(nil)
      result(nil)
    case "maximize", "unmaximize", "toggleMaximize":
      self.zoom(nil)
      result(nil)
    case "restore":
      self.deminiaturize(nil)
      result(nil)
    case "isMaximized":
      result(self.isZoomed)
    case "isFullScreen":
      result(self.styleMask.contains(.fullScreen))
    case "setFullScreen":
      let target = (call.arguments as? Bool) ?? false
      let current = self.styleMask.contains(.fullScreen)
      if target != current {
        self.toggleFullScreen(nil)
      }
      result(nil)
    case "toggleFullScreen":
      self.toggleFullScreen(nil)
      result(nil)
    case "getBounds":
      let f = self.frame
      result([
        "x": Double(f.origin.x),
        "y": Double(f.origin.y),
        "width": Double(f.size.width),
        "height": Double(f.size.height),
      ])
    case "setBounds":
      if let map = call.arguments as? [String: Any] {
        let x = (map["x"] as? NSNumber)?.doubleValue ?? Double(self.frame.origin.x)
        let y = (map["y"] as? NSNumber)?.doubleValue ?? Double(self.frame.origin.y)
        let w = (map["width"] as? NSNumber)?.doubleValue ?? Double(self.frame.size.width)
        let h = (map["height"] as? NSNumber)?.doubleValue ?? Double(self.frame.size.height)
        if w > 0 && h > 0 {
          self.setFrame(NSRect(x: x, y: y, width: w, height: h), display: true)
        }
      }
      result(nil)
    case "close":
      self.performClose(nil)
      result(nil)
    case "startDragging":
      if let event = NSApp.currentEvent {
        self.performDrag(with: event)
      }
      result(nil)
    case "setPreventClose":
      self.preventClose = (call.arguments as? Bool) ?? false
      result(nil)
    case "hide":
      self.isHiddenToTray = true
      self.orderOut(nil)
      result(nil)
    case "show", "focus":
      self.showAndFocus()
      result(nil)
    case "destroy":
      self.destroyTray()
      self.preventClose = false
      result(nil)
      NSApp.terminate(nil)
    case "trayInit":
      self.initTray()
      self.updateTrayFromArgs(call.arguments)
      result(nil)
    case "trayUpdate":
      self.updateTrayFromArgs(call.arguments)
      result(nil)
    case "trayDestroy":
      self.destroyTray()
      result(nil)
    case "taskbarUpdateButtons", "taskbarUpdateProgress", "mediaUpdateMetadata":
      // macOS Now Playing is handled natively by Rust `souvlaki`.
      result(nil)
    case "openUrl":
      self.handleOpenUrl(call.arguments, result: result)
    case "dpapiProtect":
      self.handleDpapiProtect(call.arguments, result: result)
    case "dpapiUnprotect":
      self.handleDpapiUnprotect(call.arguments, result: result)
    case "isWebView2Available":
      result(false)
    case "openWebViewAuth":
      result([
        "captured": false,
        "cancelled": false,
        "error": "Embedded WebView2 auth is not used on macOS",
      ])
    case "closeWebViewAuth":
      result(nil)
    default:
      result(FlutterMethodNotImplemented)
    }
  }

  func showAndFocus() {
    self.isHiddenToTray = false
    if self.isMiniaturized {
      self.deminiaturize(nil)
    }
    self.makeKeyAndOrderFront(nil)
    NSApp.activate(ignoringOtherApps: true)
  }

  // MARK: - NSWindowDelegate

  func windowShouldClose(_ sender: NSWindow) -> Bool {
    if preventClose {
      windowChannel?.invokeMethod("onWindowClose", arguments: nil)
      return false
    }
    return true
  }

  func windowDidMiniaturize(_ notification: Notification) {
    windowChannel?.invokeMethod("onWindowMinimize", arguments: nil)
  }

  func windowDidDeminiaturize(_ notification: Notification) {
    isHiddenToTray = false
    windowChannel?.invokeMethod("onWindowRestore", arguments: nil)
  }

  func windowDidBecomeKey(_ notification: Notification) {
    isHiddenToTray = false
    windowChannel?.invokeMethod("onWindowFocus", arguments: nil)
  }

  func windowDidResignKey(_ notification: Notification) {
    windowChannel?.invokeMethod("onWindowBlur", arguments: nil)
  }

  func windowDidResize(_ notification: Notification) {
    let zoomed = self.isZoomed
    if zoomed != lastZoomedState {
      lastZoomedState = zoomed
      windowChannel?.invokeMethod(zoomed ? "onWindowMaximize" : "onWindowUnmaximize", arguments: nil)
    }
  }

  // MARK: - Menu Bar Tray (NSStatusItem)

  private func initTray() {
    if statusItem != nil {
      return
    }
    let item = NSStatusBar.system.statusItem(withLength: NSStatusItem.squareLength)
    if let button = item.button {
      let image = NSImage(systemSymbolName: "music.note", accessibilityDescription: "Ovelo")
      image?.isTemplate = true
      button.image = image
      button.toolTip = "Ovelo"
    }

    let menu = NSMenu()
    let nowPlaying = NSMenuItem(title: "Ovelo — 待機中", action: nil, keyEquivalent: "")
    nowPlaying.isEnabled = false
    menu.addItem(nowPlaying)
    menu.addItem(.separator())

    let showItem = NSMenuItem(title: "顯示 Ovelo", action: #selector(onTrayShowClicked), keyEquivalent: "")
    showItem.target = self
    menu.addItem(showItem)

    let playPause = NSMenuItem(title: "播放", action: #selector(onTrayPlayPauseClicked), keyEquivalent: "")
    playPause.target = self
    menu.addItem(playPause)

    let prevItem = NSMenuItem(title: "上一首", action: #selector(onTrayPreviousClicked), keyEquivalent: "")
    prevItem.target = self
    menu.addItem(prevItem)

    let nextItem = NSMenuItem(title: "下一首", action: #selector(onTrayNextClicked), keyEquivalent: "")
    nextItem.target = self
    menu.addItem(nextItem)

    menu.addItem(.separator())

    let quitItem = NSMenuItem(title: "結束", action: #selector(onTrayQuitClicked), keyEquivalent: "")
    quitItem.target = self
    menu.addItem(quitItem)

    item.menu = menu
    self.statusItem = item
    self.trayNowPlayingItem = nowPlaying
    self.trayPlayPauseItem = playPause
  }

  private func updateTrayFromArgs(_ args: Any?) {
    guard let map = args as? [String: Any] else {
      return
    }
    if let tooltip = map["tooltip"] as? String {
      statusItem?.button?.toolTip = tooltip
    }
    if let label = map["nowPlayingLabel"] as? String {
      trayNowPlayingItem?.title = label
    }
    if let isPlaying = map["isPlaying"] as? Bool {
      trayPlayPauseItem?.title = isPlaying ? "暫停" : "播放"
    }
  }

  private func destroyTray() {
    if let item = statusItem {
      NSStatusBar.system.removeStatusItem(item)
      statusItem = nil
      trayNowPlayingItem = nil
      trayPlayPauseItem = nil
    }
  }

  @objc private func onTrayShowClicked() {
    windowChannel?.invokeMethod("onTrayClick", arguments: nil)
  }

  @objc private func onTrayPlayPauseClicked() {
    windowChannel?.invokeMethod("onTrayMenuAction", arguments: "play_pause")
  }

  @objc private func onTrayPreviousClicked() {
    windowChannel?.invokeMethod("onTrayMenuAction", arguments: "previous")
  }

  @objc private func onTrayNextClicked() {
    windowChannel?.invokeMethod("onTrayMenuAction", arguments: "next")
  }

  @objc private func onTrayQuitClicked() {
    windowChannel?.invokeMethod("onTrayMenuAction", arguments: "quit")
  }

  // MARK: - Browser Open

  private func handleOpenUrl(_ args: Any?, result: @escaping FlutterResult) {
    let rawUrl: String?
    if let s = args as? String {
      rawUrl = s
    } else if let map = args as? [String: Any], let s = map["url"] as? String {
      rawUrl = s
    } else {
      rawUrl = nil
    }
    guard let trimmed = rawUrl?.trimmingCharacters(in: .whitespacesAndNewlines),
          let url = URL(string: trimmed),
          let scheme = url.scheme?.lowercased(),
          scheme == "http" || scheme == "https",
          url.host != nil else {
      result(FlutterError(code: "INVALID_URL", message: "Only http:// and https:// URLs are allowed", details: nil))
      return
    }
    result(NSWorkspace.shared.open(url))
  }

  // MARK: - Keychain-Backed AES-GCM Secret Encryption (`dpapiProtect` / `dpapiUnprotect` parity)

  private func loadOrCreateMasterKey() throws -> SymmetricKey {
    let query: [String: Any] = [
      kSecClass as String: kSecClassGenericPassword,
      kSecAttrService as String: Self.keychainService,
      kSecAttrAccount as String: Self.keychainAccount,
      kSecReturnData as String: true,
      kSecMatchLimit as String: kSecMatchLimitOne,
    ]
    var item: CFTypeRef?
    let status = SecItemCopyMatching(query as CFDictionary, &item)
    if status == errSecSuccess, let data = item as? Data, data.count == 32 {
      return SymmetricKey(data: data)
    }

    let key = SymmetricKey(size: .bits256)
    let keyData = key.withUnsafeBytes { Data($0) }

    let deleteQuery: [String: Any] = [
      kSecClass as String: kSecClassGenericPassword,
      kSecAttrService as String: Self.keychainService,
      kSecAttrAccount as String: Self.keychainAccount,
    ]
    SecItemDelete(deleteQuery as CFDictionary)

    let addQuery: [String: Any] = [
      kSecClass as String: kSecClassGenericPassword,
      kSecAttrService as String: Self.keychainService,
      kSecAttrAccount as String: Self.keychainAccount,
      kSecValueData as String: keyData,
      kSecAttrAccessible as String: kSecAttrAccessibleAfterFirstUnlock,
    ]
    let addStatus = SecItemAdd(addQuery as CFDictionary, nil)
    guard addStatus == errSecSuccess else {
      throw NSError(domain: NSOSStatusErrorDomain, code: Int(addStatus))
    }
    return key
  }

  private func extractStringArg(_ args: Any?, keys: [String]) -> String? {
    if let s = args as? String {
      return s
    }
    if let map = args as? [String: Any] {
      for key in keys {
        if let s = map[key] as? String {
          return s
        }
      }
    }
    return nil
  }

  private func handleDpapiProtect(_ args: Any?, result: @escaping FlutterResult) {
    guard let plaintext = extractStringArg(args, keys: ["plaintext", "data"]),
          let data = plaintext.data(using: .utf8) else {
      result(FlutterError(code: "INVALID_ARGS", message: "Expected String plaintext", details: nil))
      return
    }
    do {
      let key = try loadOrCreateMasterKey()
      let sealed = try AES.GCM.seal(data, using: key)
      guard let combined = sealed.combined else {
        result(FlutterError(code: "KEYCHAIN_PROTECT_FAILED", message: "AES-GCM combined output nil", details: nil))
        return
      }
      result(combined.base64EncodedString())
    } catch {
      result(FlutterError(code: "KEYCHAIN_PROTECT_FAILED", message: error.localizedDescription, details: nil))
    }
  }

  private func handleDpapiUnprotect(_ args: Any?, result: @escaping FlutterResult) {
    guard let encoded = extractStringArg(args, keys: ["ciphertext", "data"]),
          let combined = Data(base64Encoded: encoded) else {
      result(FlutterError(code: "DPAPI_DECODE_FAILED", message: "Invalid Base64 ciphertext", details: nil))
      return
    }
    do {
      let key = try loadOrCreateMasterKey()
      let box = try AES.GCM.SealedBox(combined: combined)
      let plainData = try AES.GCM.open(box, using: key)
      guard let plaintext = String(data: plainData, encoding: .utf8) else {
        result(FlutterError(code: "DPAPI_UNPROTECT_FAILED", message: "Decrypted bytes are not valid UTF-8", details: nil))
        return
      }
      result(plaintext)
    } catch {
      result(FlutterError(code: "DPAPI_UNPROTECT_FAILED", message: error.localizedDescription, details: nil))
    }
  }
}
