import Flutter
import UIKit
import UniformTypeIdentifiers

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

  override func application(
    _ application: UIApplication,
    didFinishLaunchingWithOptions launchOptions: [UIApplication.LaunchOptionsKey: Any]?
  ) -> Bool {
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
