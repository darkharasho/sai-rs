import Flutter
import UIKit

@main
@objc class AppDelegate: FlutterAppDelegate, FlutterImplicitEngineDelegate {
  /// `sai/screen`: the status bar frame and safe area, for the side rail
  /// (lib/layout/screen.dart).
  private var screenChannel: FlutterMethodChannel?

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
