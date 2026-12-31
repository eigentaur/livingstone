// Turn full-bleed square artwork into a macOS app icon master (1024×1024 PNG):
// the art is scaled into Apple's 824×824 rounded-square grid, centred, with a soft
// shadow and transparency outside.
//
//   swift tools/make-icon.swift assets/brand/livingstone-source.jpeg assets/brand/livingstone-icon-1024.png [zoom]
//
// `zoom` (default 1.0) crops into the artwork's margins around the centre, so the
// subject fills more of the tile at small sizes.
import AppKit

let args = CommandLine.arguments
guard args.count == 3 || args.count == 4, let art = NSImage(contentsOfFile: args[1]) else {
    print("usage: make-icon.swift <square art> <out.png> [zoom]"); exit(2)
}
let zoom = args.count == 4 ? CGFloat(Double(args[3]) ?? 1) : 1
let canvas: CGFloat = 1024, tile: CGFloat = 824, radius: CGFloat = 185
let rep = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: 1024, pixelsHigh: 1024, bitsPerSample: 8,
                           samplesPerPixel: 4, hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB,
                           bytesPerRow: 0, bitsPerPixel: 0)!
NSGraphicsContext.saveGraphicsState()
NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: rep)
let origin = (canvas - tile) / 2
let rect = NSRect(x: origin, y: origin + 6, width: tile, height: tile)   // nudged up for the shadow
let path = NSBezierPath(roundedRect: rect, xRadius: radius, yRadius: radius)

// Shadow, as in Apple's icon template.
NSGraphicsContext.saveGraphicsState()
let shadow = NSShadow()
shadow.shadowColor = NSColor.black.withAlphaComponent(0.30)
shadow.shadowOffset = NSSize(width: 0, height: -10)
shadow.shadowBlurRadius = 24
shadow.set()
NSColor.white.setFill()
path.fill()
NSGraphicsContext.restoreGraphicsState()

// Artwork, clipped to the rounded square.
NSGraphicsContext.saveGraphicsState()
path.addClip()
let side = art.size.width / zoom
let source = NSRect(x: (art.size.width - side) / 2, y: (art.size.height - side) / 2, width: side, height: side)
art.draw(in: rect, from: source, operation: .sourceOver, fraction: 1)
NSGraphicsContext.restoreGraphicsState()

NSGraphicsContext.restoreGraphicsState()
try! rep.representation(using: .png, properties: [:])!.write(to: URL(fileURLWithPath: args[2]))
print("wrote \(args[2])")
