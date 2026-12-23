import CryptoKit
import Flutter
import UIKit
import UniformTypeIdentifiers
import UserNotifications

@main
@objc class AppDelegate: FlutterAppDelegate, FlutterImplicitEngineDelegate {
  /// `sai/screen`: the status bar frame and safe area, for the side rail
  /// (lib/layout/screen.dart).
  private var screenChannel: FlutterMethodChannel?
  /// `sai/clipboard`: whether the pasteboard holds an image (asked without
  /// reading it, so iOS shows no paste prompt) and the image itself, for
  /// attachments (lib/chat/attach_sources.dart).
  private var clipboardChannel: FlutterMethodChannel?
  /// `sai/files`: keep a folder (unsent edits) out of backups and its
  /// files encrypted while the phone is locked (lib/files/unsent_store.dart).
  private var filesChannel: FlutterMethodChannel?
  /// `sai/push`: notifications from paired desktops (lib/push/push_native.dart):
  /// APNs registration, taps, and opening a sealed note with CryptoKit.
  private var pushChannel: FlutterMethodChannel?
  /// `register` calls waiting for APNs to hand over the device token.
  private var tokenWaiters: [FlutterResult] = []
  /// A notification tapped before Dart asked for taps (`takeTap`): the
  /// one that launched the app.
  private var pendingTap: [String: Any]?
  /// Dart asked: later taps go to it as `tap`.
  private var tapsReady = false

  override func application(
    _ application: UIApplication,
    didFinishLaunchingWithOptions launchOptions: [UIApplication.LaunchOptionsKey: Any]?
  ) -> Bool {
    // Set before launch ends, so the tap that launched the app arrives.
    UNUserNotificationCenter.current().delegate = self
    return super.application(application, didFinishLaunchingWithOptions: launchOptions)
  }

  func didInitializeImplicitFlutterEngine(_ engineBridge: FlutterImplicitEngineBridge) {
    GeneratedPluginRegistrant.register(with: engineBridge.pluginRegistry)
    if let registrar = engineBridge.pluginRegistry.registrar(forPlugin: "SaiScreen") {
      let channel = FlutterMethodChannel(
        name: "sai/screen", binaryMessenger: registrar.messenger())
      channel.setMethodCallHandler { call, result in
        guard call.method == "get" else {
          result(FlutterMethodNotImplemented)
          return
        }
        result(AppDelegate.screenInfo())
      }
      screenChannel = channel
    }
    if let registrar = engineBridge.pluginRegistry.registrar(forPlugin: "SaiClipboard") {
      let channel = FlutterMethodChannel(
        name: "sai/clipboard", binaryMessenger: registrar.messenger())
      channel.setMethodCallHandler { call, result in
        switch call.method {
        case "hasImage":
          result(UIPasteboard.general.hasImages)
        case "image":
          result(AppDelegate.clipboardImage())
        default:
          result(FlutterMethodNotImplemented)
        }
      }
      clipboardChannel = channel
    }
    if let registrar = engineBridge.pluginRegistry.registrar(forPlugin: "SaiFiles") {
      let channel = FlutterMethodChannel(
        name: "sai/files", binaryMessenger: registrar.messenger())
      channel.setMethodCallHandler { call, result in
        guard call.method == "protect",
          let path = (call.arguments as? [String: Any])?["path"] as? String
        else {
          result(FlutterMethodNotImplemented)
          return
        }
        result(AppDelegate.protect(path))
      }
      filesChannel = channel
    }
    if let registrar = engineBridge.pluginRegistry.registrar(forPlugin: "SaiPush") {
      let channel = FlutterMethodChannel(
        name: "sai/push", binaryMessenger: registrar.messenger())
      channel.setMethodCallHandler { [weak self] call, result in
        guard let self = self else { return result(nil) }
        switch call.method {
        case "authorize":
          self.authorizePush(result)
        case "register":
          self.tokenWaiters.append(result)
          UIApplication.shared.registerForRemoteNotifications()
        case "cancelRegister":
          // Dart gave up waiting: fail whatever still waits.
          self.failTokenWaiters("APNs did not answer")
          result(nil)
        case "takeTap":
          self.tapsReady = true
          result(self.pendingTap)
          self.pendingTap = nil
        case "open":
          let args = call.arguments as? [String: Any]
          guard let key = (args?["key"] as? FlutterStandardTypedData)?.data,
            let sealed = args?["sealed"] as? String
          else {
            return result(nil)
          }
          result(AppDelegate.openSealed(key: key, sealed: sealed))
        default:
          result(FlutterMethodNotImplemented)
        }
      }
      pushChannel = channel
    }
  }

  /// Ask to show notifications (iOS asks the user once). `result` gets
  /// whether they may; an error is a failure to ask, not the user's no.
  /// `register` then asks APNs for the token (`{token, env}`).
  private func authorizePush(_ result: @escaping FlutterResult) {
    UNUserNotificationCenter.current().requestAuthorization(options: [.alert, .sound]) {
      granted, error in
      DispatchQueue.main.async {
        // An error is a failure to ask, not the user's no.
        if let error = error {
          return result(
            FlutterError(code: "auth", message: error.localizedDescription, details: nil))
        }
        result(granted)
      }
    }
  }

  override func application(
    _ application: UIApplication,
    didRegisterForRemoteNotificationsWithDeviceToken deviceToken: Data
  ) {
    let token = deviceToken.map { String(format: "%02x", $0) }.joined()
    // Debug builds are signed for the APNs sandbox; TestFlight and App
    // Store builds for production.
    #if DEBUG
      let env = "sandbox"
    #else
      let env = "production"
    #endif
    let waiters = tokenWaiters
    tokenWaiters = []
    for w in waiters { w(["token": token, "env": env]) }
    super.application(application, didRegisterForRemoteNotificationsWithDeviceToken: deviceToken)
  }

  override func application(
    _ application: UIApplication,
    didFailToRegisterForRemoteNotificationsWithError error: Error
  ) {
    failTokenWaiters(error.localizedDescription)
    super.application(application, didFailToRegisterForRemoteNotificationsWithError: error)
  }

  /// Answer every waiting `register` with an error (Dart: `failed`, tried
  /// again later; not the user's decline).
  private func failTokenWaiters(_ message: String) {
    let waiters = tokenWaiters
    tokenWaiters = []
    for w in waiters {
      w(FlutterError(code: "apns", message: message, details: nil))
    }
  }

  /// A tap on a notification: its sealed note (`s`) goes to Dart, which
  /// opens the chat.
  override func userNotificationCenter(
    _ center: UNUserNotificationCenter,
    didReceive response: UNNotificationResponse,
    withCompletionHandler completionHandler: @escaping () -> Void
  ) {
    if response.actionIdentifier == UNNotificationDefaultActionIdentifier {
      var info: [String: Any] = [:]
      if let s = response.notification.request.content.userInfo["s"] as? String {
        info["s"] = s
      }
      if tapsReady, let channel = pushChannel {
        channel.invokeMethod("tap", arguments: info)
      } else {
        pendingTap = info
      }
    }
    completionHandler()
  }

  /// In front, a desktop pushes only when its link is down: show it.
  override func userNotificationCenter(
    _ center: UNUserNotificationCenter,
    willPresent notification: UNNotification,
    withCompletionHandler completionHandler:
      @escaping (UNNotificationPresentationOptions) -> Void
  ) {
    completionHandler([.banner, .list, .sound])
  }

  /// Open a desktop's sealed note: standard base64 of nonce (12),
  /// ciphertext and tag (16), AES-256-GCM (docs/link-protocol.md, Push).
  /// Nil when `key` doesn't open it.
  private static func openSealed(key: Data, sealed: String) -> FlutterStandardTypedData? {
    guard key.count == 32, let data = Data(base64Encoded: sealed),
      let box = try? AES.GCM.SealedBox(combined: data),
      let plain = try? AES.GCM.open(box, using: SymmetricKey(data: key))
    else {
      return nil
    }
    return FlutterStandardTypedData(bytes: plain)
  }

  /// Keep the folder at `path` out of iCloud and device backups, and give
  /// it (and so the files made in it) "complete unless open" protection:
  /// encrypted while locked, yet new files can still be written then.
  /// False when either fails.
  private static func protect(_ path: String) -> Bool {
    var url = URL(fileURLWithPath: path, isDirectory: true)
    do {
      try FileManager.default.createDirectory(
        at: url, withIntermediateDirectories: true, attributes: nil)
      try FileManager.default.setAttributes(
        [.protectionKey: FileProtectionType.completeUnlessOpen], ofItemAtPath: path)
      var values = URLResourceValues()
      values.isExcludedFromBackup = true
      try url.setResourceValues(values)
      return true
    } catch {
      return false
    }
  }

  /// The pasteboard's image as `{data, ext}`: PNG or JPEG bytes as copied,
  /// else the image re-encoded as PNG. Nil when there is none.
  private static func clipboardImage() -> [String: Any]? {
    let pb = UIPasteboard.general
    guard pb.hasImages else { return nil }
    if let d = pb.data(forPasteboardType: UTType.png.identifier) {
      return ["data": FlutterStandardTypedData(bytes: d), "ext": "png"]
    }
    if let d = pb.data(forPasteboardType: UTType.jpeg.identifier) {
      return ["data": FlutterStandardTypedData(bytes: d), "ext": "jpg"]
    }
    if let d = pb.image?.pngData() {
      return ["data": FlutterStandardTypedData(bytes: d), "ext": "png"]
    }
    return nil
  }

  /// The foreground scene's status bar frame ([x, y, w, h]) and its key
  /// window's safe area insets ([top, left, bottom, right]), in points.
  private static func screenInfo() -> [String: Any] {
    let scenes = UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }
    let scene = scenes.first { $0.activationState == .foregroundActive } ?? scenes.first
    let window = scene?.windows.first { $0.isKeyWindow } ?? scene?.windows.first
    var out: [String: Any] = [:]
    if let f = scene?.statusBarManager?.statusBarFrame {
      out["statusBarFrame"] = [f.origin.x, f.origin.y, f.size.width, f.size.height].map {
        Double($0)
      }
    }
    if let i = window?.safeAreaInsets {
      out["safeAreaInsets"] = [i.top, i.left, i.bottom, i.right].map { Double($0) }
    }
    return out
  }
}
