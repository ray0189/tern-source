// Draws the DMG window background (original artwork): 660x420 points, rendered at 2x.
import AppKit
let W: CGFloat = 660, H: CGFloat = 420, S: CGFloat = 2
let cs = CGColorSpace(name: CGColorSpace.sRGB)!
let ctx = CGContext(data: nil, width: Int(W*S), height: Int(H*S), bitsPerComponent: 8, bytesPerRow: 0, space: cs,
                    bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)!
ctx.scaleBy(x: S, y: S)
let bg = CGGradient(colorsSpace: cs, colors: [CGColor(red: 0.05, green: 0.07, blue: 0.10, alpha: 1),
                                               CGColor(red: 0.08, green: 0.12, blue: 0.20, alpha: 1)] as CFArray, locations: [0, 1])!
ctx.drawLinearGradient(bg, start: .zero, end: CGPoint(x: W, y: H), options: [])
let glow = CGGradient(colorsSpace: cs, colors: [CGColor(red: 0.31, green: 0.84, blue: 0.75, alpha: 0.30),
                                                 CGColor(red: 0.31, green: 0.84, blue: 0.75, alpha: 0)] as CFArray, locations: [0, 1])!
ctx.drawRadialGradient(glow, startCenter: CGPoint(x: W/2, y: H - 30), startRadius: 0, endCenter: CGPoint(x: W/2, y: H - 30), endRadius: 360, options: [])
func text(_ s: String, _ size: CGFloat, _ weight: NSFont.Weight, _ y: CGFloat, _ alpha: CGFloat) {
    let attr: [NSAttributedString.Key: Any] = [.font: NSFont.systemFont(ofSize: size, weight: weight),
                                               .foregroundColor: NSColor(white: 1, alpha: alpha)]
    let str = NSAttributedString(string: s, attributes: attr)
    let line = CTLineCreateWithAttributedString(str)
    let w = CTLineGetTypographicBounds(line, nil, nil, nil)
    ctx.textPosition = CGPoint(x: (W - CGFloat(w)) / 2, y: y)
    CTLineDraw(line, ctx)
}
text("Tern", 34, .bold, H - 70, 1)
text("A fast, private browser built on Servo", 13, .regular, H - 94, 0.6)
// Arrow between the app (x=170) and Applications (x=490) icons at y = 215 (Finder coords from top).
let y = H - 215
ctx.setStrokeColor(CGColor(red: 0.31, green: 0.84, blue: 0.75, alpha: 0.9)); ctx.setLineWidth(3); ctx.setLineCap(.round)
ctx.setLineDash(phase: 0, lengths: [2, 9])
ctx.move(to: CGPoint(x: 262, y: y)); ctx.addLine(to: CGPoint(x: 388, y: y)); ctx.strokePath()
ctx.setLineDash(phase: 0, lengths: [])
ctx.move(to: CGPoint(x: 378, y: y + 10)); ctx.addLine(to: CGPoint(x: 392, y: y)); ctx.addLine(to: CGPoint(x: 378, y: y - 10)); ctx.strokePath()
text("Drag Tern into Applications", 13, .medium, 70, 0.75)
let img = ctx.makeImage()!
let rep = NSBitmapImageRep(cgImage: img); rep.size = NSSize(width: W, height: H)
try! rep.representation(using: .png, properties: [:])!.write(to: URL(fileURLWithPath: CommandLine.arguments[1]))
