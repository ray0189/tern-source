// Draws Tern's app icon (original artwork) to a 1024x1024 PNG.
import AppKit
import CoreGraphics

let size: CGFloat = 1024
let cs = CGColorSpace(name: CGColorSpace.sRGB)!
let ctx = CGContext(data: nil, width: Int(size), height: Int(size), bitsPerComponent: 8, bytesPerRow: 0,
                    space: cs, bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)!

// macOS icon grid: 824pt rounded square centred on the 1024 canvas.
let inset: CGFloat = 100
let rect = CGRect(x: inset, y: inset, width: size - 2 * inset, height: size - 2 * inset)
let squircle = CGPath(roundedRect: rect, cornerWidth: 185, cornerHeight: 185, transform: nil)

// Soft drop shadow.
ctx.saveGState()
ctx.setShadow(offset: CGSize(width: 0, height: -14), blur: 30, color: CGColor(gray: 0, alpha: 0.35))
ctx.addPath(squircle); ctx.setFillColor(CGColor(red: 0.05, green: 0.1, blue: 0.12, alpha: 1)); ctx.fillPath()
ctx.restoreGState()

// Background gradient: tide teal -> deep iris.
ctx.saveGState()
ctx.addPath(squircle); ctx.clip()
let grad = CGGradient(colorsSpace: cs, colors: [
    CGColor(red: 0.20, green: 0.84, blue: 0.74, alpha: 1),
    CGColor(red: 0.10, green: 0.45, blue: 0.62, alpha: 1),
    CGColor(red: 0.18, green: 0.14, blue: 0.42, alpha: 1)] as CFArray, locations: [0, 0.55, 1])!
ctx.drawLinearGradient(grad, start: CGPoint(x: inset, y: size - inset), end: CGPoint(x: size - inset, y: inset), options: [])
// Horizon glow.
let glow = CGGradient(colorsSpace: cs, colors: [CGColor(red: 1, green: 1, blue: 1, alpha: 0.22), CGColor(red: 1, green: 1, blue: 1, alpha: 0)] as CFArray, locations: [0, 1])!
ctx.drawRadialGradient(glow, startCenter: CGPoint(x: 360, y: 700), startRadius: 0, endCenter: CGPoint(x: 360, y: 700), endRadius: 520, options: [])
ctx.restoreGState()

// The tern, seen from below: long pointed swept wings, slim body and a deep forked tail.
// Right half is defined relative to the centre line and mirrored.
func P(_ x: CGFloat, _ y: CGFloat) -> CGPoint { CGPoint(x: 512 + x, y: y) }
func half(_ s: CGFloat) -> [(CGPoint, CGPoint, CGPoint)] {
    // (control1, control2, end) cubic segments from the head tip down to the tail notch.
    let p = { (x: CGFloat, y: CGFloat) in P(s * x, y) }
    return [
        (p(10, 662), p(20, 646), p(24, 618)),        // head
        (p(28, 600), p(40, 592), p(70, 600)),        // shoulder
        (p(170, 640), p(270, 670), p(352, 630)),     // leading edge out to the wing tip
        (p(300, 610), p(200, 570), p(72, 548)),      // trailing edge back to the body
        (p(52, 530), p(36, 500), p(30, 468)),        // flank
        (p(46, 430), p(70, 380), p(96, 330)),        // outer tail streamer
        (p(60, 360), p(28, 400), p(0, 424)),         // into the fork notch
    ]
}
let bird = CGMutablePath()
bird.move(to: P(0, 676))
for (c1, c2, e) in half(1) { bird.addCurve(to: e, control1: c1, control2: c2) }
// Left half: walk the mirrored segments in reverse back to the head tip.
let left = half(-1)
var points: [CGPoint] = [P(0, 676)] + left.map { $0.2 }
for k in stride(from: left.count - 1, through: 0, by: -1) {
    bird.addCurve(to: points[k], control1: left[k].1, control2: left[k].0)
}
bird.closeSubpath()
ctx.saveGState()
ctx.setShadow(offset: CGSize(width: 0, height: -10), blur: 22, color: CGColor(gray: 0, alpha: 0.28))
ctx.addPath(bird); ctx.setFillColor(CGColor(gray: 1, alpha: 1)); ctx.fillPath()
ctx.restoreGState()

let img = ctx.makeImage()!
let rep = NSBitmapImageRep(cgImage: img)
try! rep.representation(using: .png, properties: [:])!.write(to: URL(fileURLWithPath: CommandLine.arguments[1]))
