// Render the desk's waveform mark into all of the macOS app icon slots.
import AppKit

let output = URL(fileURLWithPath: CommandLine.arguments[1], isDirectory: true)
for size in [16, 32, 128, 256, 512] {
    for scale in [1, 2] {
        let n = size * scale
        let bitmap = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: n, pixelsHigh: n,
            bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false,
            colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
        NSGraphicsContext.saveGraphicsState()
        NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: bitmap)
        let transform = NSAffineTransform()
        transform.scale(by: CGFloat(n) / 1024)
        transform.concat()
        let bg = NSBezierPath(roundedRect: NSRect(x: 56,y: 56,width: 912,height: 912),xRadius: 204,yRadius: 204)
        NSGradient(starting: NSColor(srgbRed: 0.15,green: 0.21,blue: 0.32,alpha: 1),
                   ending: NSColor(srgbRed: 0.04,green: 0.055,blue: 0.1,alpha: 1))!.draw(in: bg, angle: -90)
        NSColor(srgbRed: 0.33,green: 0.9,blue: 0.76,alpha: 1).setFill()
        for (i,h) in [176,390,590,350,180].enumerated() {
            let box = NSRect(x: 512+(i-2)*129-43,y: 512-h/2,width: 86,height: h)
            NSBezierPath(roundedRect: box, xRadius: 43, yRadius: 43).fill()
        }
        NSGraphicsContext.restoreGraphicsState()
        let suffix = scale == 1 ? "" : "@2x"
        let url = output.appendingPathComponent("icon_\(size)x\(size)\(suffix).png")
        try bitmap.representation(using: .png, properties: [:])!.write(to: url)
    }
}
