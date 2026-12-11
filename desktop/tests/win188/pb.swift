// Mac 剪贴板测试辅助：info（类型、图片尺寸、文件）/ setimg <png> / setfiles <path>... / settext <text>
import AppKit
let pb = NSPasteboard.general
let a = CommandLine.arguments.dropFirst()
switch a.first ?? "info" {
case "setimg":
    pb.clearContents(); pb.setData(try! Data(contentsOf: URL(fileURLWithPath: a.dropFirst().first!)), forType: .png)
case "setfiles":
    pb.clearContents(); pb.writeObjects(a.dropFirst().map { URL(fileURLWithPath: $0) as NSURL })
case "settext":
    pb.clearContents(); pb.setString(a.dropFirst().joined(separator: " "), forType: .string)
default: break
}
var o: [String: Any] = ["change": pb.changeCount]
if let img = NSImage(pasteboard: pb), let rep = img.representations.first { o["image"] = [rep.pixelsWide, rep.pixelsHigh] }
if let urls = pb.readObjects(forClasses: [NSURL.self], options: [.urlReadingFileURLsOnly: true]) as? [URL], !urls.isEmpty {
    o["files"] = urls.map { ["path": $0.path, "size": (try? FileManager.default.attributesOfItem(atPath: $0.path)[.size] as? Int) ?? -1] }
}
if let t = pb.string(forType: .string) { o["text"] = String(t.prefix(80)) }
print(String(data: try! JSONSerialization.data(withJSONObject: o), encoding: .utf8)!)
