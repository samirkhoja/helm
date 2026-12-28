// Helm's app icon, the source of build/appicon.png:
//   swift build/appicon.swift build/appicon.png
// The iPhone app's is the inside of the same tile, up to the edges, since iOS
// cuts the corners itself:
//   swift build/appicon.swift ios/HelmRemote/Assets.xcassets/AppIcon.appiconset/icon.png ios
import AppKit
import CoreGraphics

func rgb(_ hex: UInt32, _ alpha: CGFloat = 1) -> CGColor {
    CGColor(
        srgbRed: CGFloat((hex >> 16) & 0xff) / 255,
        green: CGFloat((hex >> 8) & 0xff) / 255,
        blue: CGFloat(hex & 0xff) / 255,
        alpha: alpha)
}

let size = 1024
let ios = CommandLine.arguments.dropFirst(2).first == "ios"
let space = CGColorSpace(name: CGColorSpace.sRGB)!
let ctx = CGContext(
    data: nil, width: size, height: size, bitsPerComponent: 8, bytesPerRow: 0,
    space: space, bitmapInfo: (ios ? CGImageAlphaInfo.noneSkipLast : .premultipliedLast).rawValue)!
// Draw top-down, like the design grid.
ctx.translateBy(x: 0, y: CGFloat(size))
ctx.scaleBy(x: 1, y: -1)

func gradient(_ colors: [CGColor]) -> CGGradient {
    CGGradient(colorsSpace: space, colors: colors as CFArray, locations: nil)!
}

// The tile: macOS's icon grid (an 824 pt rounded square on a 1024 canvas).
let tile = CGRect(x: 100, y: 100, width: 824, height: 824)
// iOS gets the tile as large as the canvas.
let scale = ios ? CGFloat(size) / tile.width : 1
if ios {
    ctx.scaleBy(x: scale, y: scale)
    ctx.translateBy(x: -tile.minX, y: -tile.minY)
}
let tilePath = CGPath(roundedRect: tile, cornerWidth: 185, cornerHeight: 185, transform: nil)

if !ios {
    ctx.saveGState()
    ctx.setShadow(offset: CGSize(width: 0, height: 10), blur: 28, color: rgb(0x000000, 0.45))
    ctx.addPath(tilePath)
    ctx.setFillColor(rgb(0x1b1a18))
    ctx.fillPath()
    ctx.restoreGState()
}

ctx.saveGState()
if !ios {
    ctx.addPath(tilePath)
    ctx.clip()
}
ctx.drawLinearGradient(
    gradient([rgb(0x2a2824), rgb(0x161513)]),
    start: CGPoint(x: 512, y: 100), end: CGPoint(x: 512, y: 924), options: [])
// A soft warm glow behind the H.
ctx.drawRadialGradient(
    gradient([rgb(0xd9a07f, 0.10), rgb(0xd9a07f, 0)]),
    startCenter: CGPoint(x: 512, y: 470), startRadius: 0,
    endCenter: CGPoint(x: 512, y: 470), endRadius: 420, options: [])
ctx.restoreGState()

// A hairline along the tile's edge, brighter at the top.
if !ios {
    ctx.saveGState()
    ctx.addPath(tilePath)
    ctx.setLineWidth(3)
    ctx.replacePathWithStrokedPath()
    ctx.clip()
    ctx.drawLinearGradient(
        gradient([rgb(0xffeed6, 0.16), rgb(0xffeed6, 0.03)]),
        start: CGPoint(x: 512, y: 100), end: CGPoint(x: 512, y: 924), options: [])
    ctx.restoreGState()
}

// The H: a sand stem and a clay stem.
let top: CGFloat = 268, bottom: CGFloat = 756
let stemWidth: CGFloat = 116
func stem(x: CGFloat, colors: [CGColor]) {
    let rect = CGRect(x: x, y: top, width: stemWidth, height: bottom - top)
    ctx.saveGState()
    ctx.addPath(CGPath(roundedRect: rect, cornerWidth: 26, cornerHeight: 26, transform: nil))
    ctx.clip()
    ctx.drawLinearGradient(
        gradient(colors), start: CGPoint(x: x, y: top), end: CGPoint(x: x + stemWidth, y: bottom),
        options: [])
    ctx.restoreGState()
}
stem(x: 314, colors: [rgb(0xf4efe7), rgb(0xd9cfbf)])
stem(x: 594, colors: [rgb(0xebbc9c), rgb(0xc4825e)])

// The crossbar: a pill cut into both stems, holding three dots, from sand
// to clay: a conversation, and agents working together.
let pill = CGRect(x: 384, y: 440, width: 256, height: 144)
let pillPath = CGPath(roundedRect: pill, cornerWidth: 72, cornerHeight: 72, transform: nil)
// A gap around the bubble, cut into the stems.
ctx.saveGState()
ctx.addPath(CGPath(roundedRect: pill.insetBy(dx: -14, dy: -14), cornerWidth: 86, cornerHeight: 86, transform: nil))
ctx.setFillColor(rgb(0x221f1c))
ctx.fillPath()
ctx.restoreGState()
// The bubble itself, lifted a little.
ctx.saveGState()
// Shadows don't scale with what's drawn.
ctx.setShadow(
    offset: CGSize(width: 0, height: 6 * scale), blur: 14 * scale, color: rgb(0x000000, 0.35))
ctx.addPath(pillPath)
ctx.setFillColor(rgb(0x2e2b27))
ctx.fillPath()
ctx.restoreGState()
ctx.saveGState()
ctx.addPath(pillPath)
ctx.setLineWidth(3)
ctx.setStrokeColor(rgb(0xffeed6, 0.12))
ctx.strokePath()
ctx.restoreGState()

let dots: [(CGFloat, UInt32)] = [(452, 0xf1ece4), (512, 0xe4c0a2), (572, 0xd9a07f)]
for (x, color) in dots {
    ctx.addEllipse(in: CGRect(x: x - 20, y: 512 - 20, width: 40, height: 40))
    ctx.setFillColor(rgb(color))
    ctx.fillPath()
}

let image = ctx.makeImage()!
let rep = NSBitmapImageRep(cgImage: image)
let png = rep.representation(using: .png, properties: [:])!
try! png.write(to: URL(fileURLWithPath: CommandLine.arguments[1]))
