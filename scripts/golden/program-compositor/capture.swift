// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity

// Capture the program-compositor golden frames in a WKWebView (the engine
// Mix runs in). Usage, from the repo root (see run.sh):
//   swift scripts/golden/program-compositor/capture.swift <bundle.js> <out-dir>
// Writes sources/<name>.png, <case>.png, cases.json and grade.json
// (colour-grade patches drawn by DOM CSS filters, sampled from a
// snapshot and converted to sRGB) into <out-dir>.

import AppKit
import Foundation
import WebKit

let args = CommandLine.arguments
guard args.count == 3 else {
    FileHandle.standardError.write("usage: capture.swift <bundle.js> <out-dir>\n".data(using: .utf8)!)
    exit(2)
}
let bundle = try String(contentsOfFile: args[1], encoding: .utf8)
let outDir = URL(fileURLWithPath: args[2], isDirectory: true)

func writeDataUrl(_ dataUrl: String, to url: URL) throws {
    guard let comma = dataUrl.firstIndex(of: ","),
          let data = Data(base64Encoded: String(dataUrl[dataUrl.index(after: comma)...]))
    else { throw NSError(domain: "capture", code: 1) }
    try data.write(to: url)
}

func fail(_ message: String) -> Never {
    FileHandle.standardError.write("capture failed: \(message)\n".data(using: .utf8)!)
    exit(1)
}

final class Capture: NSObject, WKNavigationDelegate {
    let webView = WKWebView(frame: NSRect(x: 0, y: 0, width: 400, height: 400))
    // Off-screen window so the web view actually composites for snapshots.
    let window = NSWindow(
        contentRect: NSRect(x: -10000, y: -10000, width: 400, height: 400),
        styleMask: [.borderless], backing: .buffered, defer: false)

    func start() {
        window.contentView = webView
        window.orderBack(nil)
        webView.navigationDelegate = self
        webView.loadHTMLString("<!doctype html><html><body></body></html>", baseURL: nil)
    }

    func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
        webView.evaluateJavaScript(bundle + "\n;JSON.stringify(renderProgramGoldens())") { result, error in
            do {
                if let error { throw error }
                guard let json = result as? String,
                      let obj = try JSONSerialization.jsonObject(with: Data(json.utf8)) as? [String: Any],
                      let sources = obj["sources"] as? [String: String],
                      let cases = obj["cases"] as? [[String: Any]]
                else { throw NSError(domain: "capture", code: 2) }
                let fm = FileManager.default
                let sourceDir = outDir.appendingPathComponent("sources", isDirectory: true)
                try fm.createDirectory(at: sourceDir, withIntermediateDirectories: true)
                for (name, png) in sources {
                    try writeDataUrl(png, to: sourceDir.appendingPathComponent("\(name).png"))
                }
                var manifest = obj
                manifest["os"] = ProcessInfo.processInfo.operatingSystemVersionString
                manifest["sources"] = sources.keys.sorted().map { "sources/\($0).png" }
                var stripped: [[String: Any]] = []
                for c in cases {
                    guard let name = c["name"] as? String, let png = c["png"] as? String else { continue }
                    try writeDataUrl(png, to: outDir.appendingPathComponent("\(name).png"))
                    var entry = c
                    entry["png"] = "\(name).png"
                    stripped.append(entry)
                }
                manifest["cases"] = stripped
                let data = try JSONSerialization.data(
                    withJSONObject: manifest, options: [.prettyPrinted, .sortedKeys])
                try data.write(to: outDir.appendingPathComponent("cases.json"))
                print("wrote \(stripped.count) cases and \(sources.count) sources to \(outDir.path)")
                self.captureGrades()
            } catch {
                FileHandle.standardError.write("capture failed: \(error)\n".data(using: .utf8)!)
                exit(1)
            }
        }
    }
}

extension Capture {
    func captureGrades() {
        webView.evaluateJavaScript("JSON.stringify(layoutGradePatches())") { result, error in
            if let error { fail("\(error)") }
            guard let json = result as? String,
                  var layout = try? JSONSerialization.jsonObject(with: Data(json.utf8)) as? [String: Any],
                  let patch = layout["patch"] as? Int,
                  let colors = layout["colors"] as? [[Int]],
                  let cases = layout["cases"] as? [[String: Any]]
            else { fail("bad grade layout") }
            // Let the page paint before snapshotting.
            DispatchQueue.main.asyncAfter(deadline: .now() + 1.0) {
                let config = WKSnapshotConfiguration()
                config.rect = NSRect(x: 0, y: 0, width: patch * colors.count, height: patch * cases.count)
                self.webView.takeSnapshot(with: config) { image, error in
                    guard let image, let cg = image.cgImage(forProposedRect: nil, context: nil, hints: nil)
                    else { fail("snapshot: \(String(describing: error))") }
                    // Redraw into an sRGB bitmap (colour-managed conversion).
                    let w = cg.width, h = cg.height
                    guard let srgb = CGColorSpace(name: CGColorSpace.sRGB),
                          let ctx = CGContext(
                              data: nil, width: w, height: h, bitsPerComponent: 8, bytesPerRow: w * 4,
                              space: srgb, bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)
                    else { fail("bitmap context") }
                    ctx.draw(cg, in: CGRect(x: 0, y: 0, width: w, height: h))
                    guard let data = ctx.data else { fail("bitmap data") }
                    let px = data.bindMemory(to: UInt8.self, capacity: w * h * 4)
                    let scale = Double(w) / Double(patch * colors.count)
                    var outCases: [[String: Any]] = []
                    for c in cases {
                        guard let row = c["row"] as? Int else { continue }
                        var outs: [[Int]] = []
                        for col in 0..<colors.count {
                            // Average the middle 8x8 points of the patch.
                            var sum = [0, 0, 0], n = 0
                            for dy in -4..<4 {
                                for dx in -4..<4 {
                                    let x = Int((Double(col * patch + patch / 2 + dx) + 0.5) * scale)
                                    // Bitmap memory runs top row first.
                                    let y = Int((Double(row * patch + patch / 2 + dy) + 0.5) * scale)
                                    let i = (y * w + x) * 4
                                    sum[0] += Int(px[i]); sum[1] += Int(px[i + 1]); sum[2] += Int(px[i + 2])
                                    n += 1
                                }
                            }
                            outs.append(sum.map { Int((Double($0) / Double(n)).rounded()) })
                        }
                        var entry = c
                        entry["out"] = outs
                        outCases.append(entry)
                    }
                    layout["cases"] = outCases
                    layout["snapshotScale"] = scale
                    do {
                        let data = try JSONSerialization.data(
                            withJSONObject: layout, options: [.prettyPrinted, .sortedKeys])
                        try data.write(to: outDir.appendingPathComponent("grade.json"))
                    } catch { fail("\(error)") }
                    print("wrote \(outCases.count) grade cases (snapshot scale \(scale))")
                    exit(0)
                }
            }
        }
    }
}

let app = NSApplication.shared
let capture = Capture()
capture.start()
app.run()
