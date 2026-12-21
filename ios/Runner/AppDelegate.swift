import Flutter
import UIKit

@main
@objc class AppDelegate: FlutterAppDelegate, FlutterImplicitEngineDelegate {
  override func application(
    _ application: UIApplication,
    didFinishLaunchingWithOptions launchOptions: [UIApplication.LaunchOptionsKey: Any]?
  ) -> Bool {
    return super.application(application, didFinishLaunchingWithOptions: launchOptions)
  }

  func didInitializeImplicitFlutterEngine(_ engineBridge: FlutterImplicitEngineBridge) {
    GeneratedPluginRegistrant.register(with: engineBridge.pluginRegistry)
    let channel = FlutterMethodChannel(
      name: "ppdesk/device",
      binaryMessenger: engineBridge.applicationRegistrar.messenger()
    )
    channel.setMethodCallHandler { call, result in
      if call.method == "deviceName" {
        result(self.systemDeviceName())
      } else {
        result(FlutterMethodNotImplemented)
      }
    }
  }

  /// 系统设备名：优先使用用户给手机起的名字。
  /// iOS 16+ 没有 Apple 批准的 user-assigned-device-name entitlement 时 UIDevice.name 只返回 "iPhone"，
  /// 此时退回到系统主机名（去掉 .local），比 gethostname 的 localhost 有意义
  private func systemDeviceName() -> String {
    let name = UIDevice.current.name.trimmingCharacters(in: .whitespacesAndNewlines)
    let generic = name.isEmpty || name == "iPhone" || name == "iPad" || name == "iPod touch"
    if !generic { return name }
    let host = ProcessInfo.processInfo.hostName.trimmingCharacters(in: .whitespacesAndNewlines)
    let h = host.replacingOccurrences(of: ".local", with: "", options: .caseInsensitive)
    if !h.isEmpty && h.lowercased() != "localhost" { return h }
    return name.isEmpty ? "iPhone" : name
  }
}
