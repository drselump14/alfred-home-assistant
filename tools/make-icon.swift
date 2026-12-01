// Renders workflow/icon.png (512x512): house + chat bubble on a blue squircle.
// Run: swift tools/make-icon.swift workflow/icon.png
import AppKit

let size: CGFloat = 512
let out = CommandLine.arguments.count > 1 ? CommandLine.arguments[1] : "icon.png"
let rep = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: Int(size), pixelsHigh: Int(size),
                           bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false,
                           colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
NSGraphicsContext.saveGraphicsState()
NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: rep)
let ctx = NSGraphicsContext.current!.cgContext

// Background squircle with gradient
let inset: CGFloat = 24
let bg = CGRect(x: inset, y: inset, width: size - 2 * inset, height: size - 2 * inset)
let bgPath = CGPath(roundedRect: bg, cornerWidth: 104, cornerHeight: 104, transform: nil)
ctx.saveGState()
ctx.setShadow(offset: CGSize(width: 0, height: -6), blur: 16, color: NSColor.black.withAlphaComponent(0.25).cgColor)
ctx.addPath(bgPath); ctx.setFillColor(NSColor.black.cgColor); ctx.fillPath()
ctx.restoreGState()
ctx.saveGState()
ctx.addPath(bgPath); ctx.clip()
let grad = CGGradient(colorsSpace: CGColorSpaceCreateDeviceRGB(),
                      colors: [NSColor(srgbRed: 0.27, green: 0.80, blue: 0.98, alpha: 1).cgColor,
                               NSColor(srgbRed: 0.04, green: 0.45, blue: 0.84, alpha: 1).cgColor] as CFArray,
                      locations: [0, 1])!
ctx.drawLinearGradient(grad, start: CGPoint(x: 0, y: size), end: CGPoint(x: size, y: 0), options: [])
ctx.restoreGState()

// House outline (white, rounded strokes)
let white = NSColor.white.cgColor
ctx.setStrokeColor(white)
ctx.setLineWidth(30)
ctx.setLineJoin(.round); ctx.setLineCap(.round)
let house = CGMutablePath()
house.move(to: CGPoint(x: 118, y: 250))        // left eave
house.addLine(to: CGPoint(x: 236, y: 360))     // roof peak
house.addLine(to: CGPoint(x: 354, y: 250))     // right eave
house.move(to: CGPoint(x: 148, y: 272))
house.addLine(to: CGPoint(x: 148, y: 118))     // left wall
house.addLine(to: CGPoint(x: 250, y: 118))     // floor up to bubble
ctx.addPath(house); ctx.strokePath()

// Chat bubble (filled white) overlapping bottom-right
let bubble = CGRect(x: 236, y: 112, width: 176, height: 132)
ctx.saveGState()
ctx.setShadow(offset: CGSize(width: 0, height: -4), blur: 10, color: NSColor.black.withAlphaComponent(0.22).cgColor)
let bp = CGMutablePath()
bp.addRoundedRect(in: bubble, cornerWidth: 46, cornerHeight: 46)
bp.move(to: CGPoint(x: 300, y: 120))
bp.addLine(to: CGPoint(x: 272, y: 74))          // tail
bp.addLine(to: CGPoint(x: 340, y: 116))
ctx.addPath(bp); ctx.setFillColor(white); ctx.fillPath()
ctx.restoreGState()

// Three dots in the bubble
ctx.setFillColor(NSColor(srgbRed: 0.05, green: 0.50, blue: 0.88, alpha: 1).cgColor)
for i in 0..<3 {
    let cx = 280 + CGFloat(i) * 44
    ctx.fillEllipse(in: CGRect(x: cx - 15, y: 178 - 15, width: 30, height: 30))
}

NSGraphicsContext.restoreGraphicsState()
try! rep.representation(using: .png, properties: [:])!.write(to: URL(fileURLWithPath: out))
print("wrote \(out)")
