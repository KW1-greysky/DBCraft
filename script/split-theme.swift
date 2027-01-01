// Join a light and a dark screenshot of the same window along a diagonal (macOS only).
// swift script/split-theme.swift light.png dark.png out.png
import AppKit

let args = CommandLine.arguments
guard args.count == 4 else {
    FileHandle.standardError.write(Data("usage: split-theme.swift LIGHT DARK OUT\n".utf8))
    exit(2)
}

func load(_ path: String) -> CGImage {
    guard let data = FileManager.default.contents(atPath: path),
          let image = NSBitmapImageRep(data: data)?.cgImage
    else {
        FileHandle.standardError.write(Data("cannot read \(path)\n".utf8))
        exit(1)
    }
    return image
}

let light = load(args[1])
let dark = load(args[2])
let width = light.width, height = light.height
guard dark.width == width, dark.height == height,
      let context = CGContext(
          data: nil, width: width, height: height, bitsPerComponent: 8, bytesPerRow: 0,
          space: CGColorSpace(name: CGColorSpace.sRGB)!, bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)
else {
    FileHandle.standardError.write(Data("the two images must have the same size\n".utf8))
    exit(1)
}

let w = CGFloat(width), h = CGFloat(height)
let full = CGRect(x: 0, y: 0, width: w, height: h)
context.draw(light, in: full)

// The origin is bottom left: the cut runs from 62 % at the top to 38 % at the bottom.
let top = CGPoint(x: w * 0.62, y: h), bottom = CGPoint(x: w * 0.38, y: 0)
context.saveGState()
context.beginPath()
context.addLines(between: [top, CGPoint(x: w, y: h), CGPoint(x: w, y: 0), bottom])
context.closePath()
context.clip()
context.draw(dark, in: full)
context.restoreGState()

context.setStrokeColor(CGColor(srgbRed: 0.23, green: 0.51, blue: 0.96, alpha: 1))
context.setLineWidth(3)
context.strokeLineSegments(between: [top, bottom])

guard let joined = context.makeImage(),
      let png = NSBitmapImageRep(cgImage: joined).representation(using: .png, properties: [:]),
      FileManager.default.createFile(atPath: args[3], contents: png)
else {
    FileHandle.standardError.write(Data("cannot write \(args[3])\n".utf8))
    exit(1)
}
