import CoreGraphics
import Foundation
// e2e helper (scripts/e2e/run.sh): prints the window number of the largest on-screen window owned by a process whose name matches argv[1] (case-insensitive).
let want = CommandLine.arguments.count > 1 ? CommandLine.arguments[1].lowercased() : "synk"
let list = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID) as? [[String: Any]] ?? []
var best: (Int, Double)? = nil
for w in list {
  guard let owner = (w[kCGWindowOwnerName as String] as? String)?.lowercased(), owner == want else { continue }
  guard let layer = w[kCGWindowLayer as String] as? Int, layer == 0 else { continue }
  let b = w[kCGWindowBounds as String] as? [String: Double] ?? [:]
  let area = (b["Width"] ?? 0) * (b["Height"] ?? 0)
  if let n = w[kCGWindowNumber as String] as? Int, best == nil || area > best!.1 { best = (n, area) }
}
if let b = best { print(b.0) }
