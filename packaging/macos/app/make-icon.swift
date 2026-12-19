// Draws the LanMesh app icon (1024x1024 PNG): a mesh of four linked nodes on a blue-teal tile.
// usage: swift make-icon.swift out.png
import AppKit

let size = 1024.0
let img = NSImage(size: NSSize(width: size, height: size))
img.lockFocus()
let ctx = NSGraphicsContext.current!.cgContext
let tile = CGRect(x: 100, y: 100, width: 824, height: 824)
let path = CGPath(roundedRect: tile, cornerWidth: 185, cornerHeight: 185, transform: nil)
ctx.addPath(path)
ctx.clip()
let colors = [NSColor(calibratedRed: 0.10, green: 0.23, blue: 0.55, alpha: 1).cgColor,
              NSColor(calibratedRed: 0.05, green: 0.62, blue: 0.66, alpha: 1).cgColor] as CFArray
let grad = CGGradient(colorsSpace: CGColorSpaceCreateDeviceRGB(), colors: colors, locations: [0, 1])!
ctx.drawLinearGradient(grad, start: CGPoint(x: 100, y: 924), end: CGPoint(x: 924, y: 100), options: [])

let nodes = [CGPoint(x: 512, y: 735), CGPoint(x: 290, y: 400), CGPoint(x: 734, y: 400), CGPoint(x: 512, y: 520)]
ctx.setStrokeColor(NSColor(white: 1, alpha: 0.85).cgColor)
ctx.setLineWidth(30)
ctx.setLineCap(.round)
for (a, b) in [(0, 1), (0, 2), (1, 2), (0, 3), (1, 3), (2, 3)] {
    ctx.move(to: nodes[a]); ctx.addLine(to: nodes[b])
}
ctx.strokePath()
for (i, p) in nodes.enumerated() {
    let r = i == 3 ? 78.0 : 92.0
    ctx.setFillColor(NSColor.white.cgColor)
    ctx.fillEllipse(in: CGRect(x: p.x - r, y: p.y - r, width: 2 * r, height: 2 * r))
    ctx.setFillColor((i == 3 ? NSColor(calibratedRed: 0.98, green: 0.65, blue: 0.15, alpha: 1)
                             : NSColor(calibratedRed: 0.08, green: 0.40, blue: 0.62, alpha: 1)).cgColor)
    let ir = r * 0.52
    ctx.fillEllipse(in: CGRect(x: p.x - ir, y: p.y - ir, width: 2 * ir, height: 2 * ir))
}
img.unlockFocus()
let rep = NSBitmapImageRep(data: img.tiffRepresentation!)!
try! rep.representation(using: .png, properties: [:])!.write(to: URL(fileURLWithPath: CommandLine.arguments[1]))
