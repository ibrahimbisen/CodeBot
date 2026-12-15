// Puts a rendered macOS icon tile (the rounded square of Icon Composer, without margin) on the canvas of the macOS
// icon grid: the tile is drawn at <side> pixels (824/1024 of the canvas) in the center, with the drop shadow of the
// macOS app icon template.
//
//   swift scripts/macos-icon-frame.swift <tile.png> <canvas size in pixels> <side in pixels> <out.png>
//
// Used by scripts/compile-macos-icon.ts. macOS only (CoreGraphics, ImageIO).
import CoreGraphics
import Foundation
import ImageIO
import UniformTypeIdentifiers

let arguments = CommandLine.arguments
guard arguments.count == 5, let size = Int(arguments[2]), let sidePixels = Int(arguments[3]), size > 0, sidePixels > 0
else {
  FileHandle.standardError.write("Usage: macos-icon-frame.swift <tile.png> <size> <side> <out.png>\n".data(using: .utf8)!)
  exit(2)
}
guard
  let source = CGImageSourceCreateWithURL(URL(fileURLWithPath: arguments[1]) as CFURL, nil),
  let tile = CGImageSourceCreateImageAtIndex(source, 0, nil)
else {
  FileHandle.standardError.write("The tile \(arguments[1]) cannot be read.\n".data(using: .utf8)!)
  exit(1)
}

let canvas = CGFloat(size)
let unit = canvas / 1024
let side = CGFloat(sidePixels)
let origin = ((canvas - side) / 2).rounded()
guard
  let space = CGColorSpace(name: CGColorSpace.sRGB),
  let context = CGContext(
    data: nil, width: size, height: size, bitsPerComponent: 8, bytesPerRow: 0, space: space,
    bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)
else { exit(1) }
context.interpolationQuality = .high
// The shadow of the macOS app icon template: down 10, blur 10, black at 30 % (in points of the 1024 grid). Small
// icons get a lighter shadow, so that it does not blur their edge.
let opacity: CGFloat = size >= 64 ? 0.3 : 0.2
context.setShadow(
  offset: CGSize(width: 0, height: -10 * unit), blur: max(10 * unit, 1),
  color: CGColor(srgbRed: 0, green: 0, blue: 0, alpha: opacity))
// A tile rendered at its pixel size is drawn 1:1; a larger tile (small sizes) is scaled down.
context.draw(tile, in: CGRect(x: origin, y: origin, width: side, height: side))

guard
  let image = context.makeImage(),
  let destination = CGImageDestinationCreateWithURL(
    URL(fileURLWithPath: arguments[4]) as CFURL, UTType.png.identifier as CFString, 1, nil)
else { exit(1) }
CGImageDestinationAddImage(destination, image, nil)
exit(CGImageDestinationFinalize(destination) ? 0 : 1)
