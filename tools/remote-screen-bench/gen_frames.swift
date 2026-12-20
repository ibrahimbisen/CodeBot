// Makes the synthetic test pictures of the remote screen bench as raw NV12 files (BT.709, video range):
// a CAD-like window with a turning shaded 3D model (120 pictures, one turn), a text page that scrolls (72 pictures,
// a seamless loop) and a still picture with a text cursor (2 pictures).
//
//   swiftc -O gen_frames.swift -o gen_frames && ./gen_frames <folder> <width> <height>
import CoreGraphics
import CoreText
import Foundation

let arguments = CommandLine.arguments
guard arguments.count >= 4, let W = Int(arguments[2]), let H = Int(arguments[3]) else {
    print("usage: gen_frames <folder> <width> <height>")
    exit(2)
}
let folder = URL(fileURLWithPath: arguments[1])
try? FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
let s = CGFloat(W) / 1920.0
let space = CGColorSpace(name: CGColorSpace.sRGB)!
let bitmapInfo = CGImageAlphaInfo.noneSkipFirst.rawValue | CGBitmapInfo.byteOrder32Little.rawValue

func makeContext() -> CGContext {
    let context = CGContext(data: nil, width: W, height: H, bitsPerComponent: 8, bytesPerRow: W * 4, space: space, bitmapInfo: bitmapInfo)!
    // A top-left origin, as a screen.
    context.translateBy(x: 0, y: CGFloat(H))
    context.scaleBy(x: 1, y: -1)
    return context
}

func gray(_ value: CGFloat, _ alpha: CGFloat = 1) -> CGColor { CGColor(srgbRed: value, green: value, blue: value, alpha: alpha) }
func rgb(_ r: CGFloat, _ g: CGFloat, _ b: CGFloat, _ a: CGFloat = 1) -> CGColor { CGColor(srgbRed: r, green: g, blue: b, alpha: a) }

var fonts: [String: CTFont] = [:]
func font(_ name: String, _ size: CGFloat) -> CTFont {
    let key = "\(name)-\(size)"
    if let found = fonts[key] { return found }
    let made = CTFontCreateWithName(name as CFString, size, nil)
    fonts[key] = made
    return made
}

func text(_ context: CGContext, _ string: String, _ x: CGFloat, _ y: CGFloat, _ size: CGFloat, _ color: CGColor, mono: Bool = false) {
    let attributes: [NSAttributedString.Key: Any] = [
        NSAttributedString.Key(kCTFontAttributeName as String): font(mono ? "Menlo" : "Helvetica Neue", size),
        NSAttributedString.Key(kCTForegroundColorAttributeName as String): color,
    ]
    let line = CTLineCreateWithAttributedString(NSAttributedString(string: string, attributes: attributes))
    context.saveGState()
    context.translateBy(x: x, y: y)
    context.scaleBy(x: 1, y: -1)
    context.textPosition = .zero
    CTLineDraw(line, context)
    context.restoreGState()
}

let toolbarHeight = 96 * s
let panelWidth = 300 * s
let statusHeight = 26 * s
let viewport = CGRect(x: panelWidth, y: toolbarHeight, width: CGFloat(W) - panelWidth, height: CGFloat(H) - toolbarHeight - statusHeight)

func chrome(_ context: CGContext, caret: Bool) {
    context.setFillColor(gray(0.93))
    context.fill(CGRect(x: 0, y: 0, width: CGFloat(W), height: toolbarHeight))
    let tabs = ["Features", "Sketch", "Surfaces", "Sheet Metal", "Weldments", "Evaluate", "Dimensions", "Add-Ins", "Simulation"]
    var x = 16 * s
    for (index, tab) in tabs.enumerated() {
        text(context, tab, x, 22 * s, 13 * s, index == 0 ? rgb(0.05, 0.35, 0.75) : gray(0.2))
        x += CGFloat(tab.count) * 8 * s + 26 * s
    }
    let tools = ["Extrude", "Revolve", "Sweep", "Loft", "Cut", "Hole", "Fillet", "Chamfer", "Pattern", "Rib", "Draft", "Shell", "Wrap", "Mirror", "Plane", "Axis", "Curves", "Measure"]
    for (index, tool) in tools.enumerated() {
        let left = 14 * s + CGFloat(index) * 74 * s
        context.setFillColor(rgb(0.30 + CGFloat(index % 5) * 0.1, 0.52, 0.80 - CGFloat(index % 3) * 0.15))
        context.fill(CGRect(x: left + 14 * s, y: 36 * s, width: 28 * s, height: 28 * s))
        context.setStrokeColor(gray(0.25))
        context.setLineWidth(1 * s)
        context.stroke(CGRect(x: left + 14 * s, y: 36 * s, width: 28 * s, height: 28 * s))
        text(context, tool, left + 4 * s, 84 * s, 11 * s, gray(0.15))
    }
    context.setFillColor(gray(0.6))
    context.fill(CGRect(x: 0, y: toolbarHeight - 1, width: CGFloat(W), height: 1))
    context.setFillColor(gray(1))
    context.fill(CGRect(x: 0, y: toolbarHeight, width: panelWidth, height: CGFloat(H) - toolbarHeight))
    let tree = ["Part1 (Default)", "  History", "  Sensors", "  Annotations", "  Solid Bodies(1)", "  Material <not specified>", "  Front Plane", "  Top Plane", "  Right Plane", "  Origin", "  Boss-Extrude1", "    Sketch1", "  Cut-Extrude1", "    Sketch2", "  Fillet1", "  Fillet2", "  Chamfer1", "  CirPattern1", "  Sweep1", "    Sketch3", "    Helix/Spiral1", "  Shell1", "  M6x1.0 Tapped Hole1", "  LPattern1", "  Mirror1", "  Draft1", "  Rib1", "  Dome1"]
    for (index, item) in tree.enumerated() {
        let y = toolbarHeight + 26 * s + CGFloat(index) * 21 * s
        if index == 10 {
            context.setFillColor(rgb(0.80, 0.88, 0.98))
            context.fill(CGRect(x: 0, y: y - 15 * s, width: panelWidth, height: 21 * s))
        }
        text(context, item, 12 * s, y, 13 * s, gray(0.1))
    }
    let field = CGRect(x: 12 * s, y: CGFloat(H) - statusHeight - 60 * s, width: panelWidth - 24 * s, height: 26 * s)
    context.setStrokeColor(gray(0.5))
    context.setLineWidth(1 * s)
    context.stroke(field)
    text(context, "D1@Sketch1 = 42.50mm", field.minX + 6 * s, field.minY + 18 * s, 13 * s, gray(0.1), mono: true)
    if caret {
        context.setFillColor(gray(0))
        context.fill(CGRect(x: field.minX + 170 * s, y: field.minY + 4 * s, width: 1.5 * s, height: 18 * s))
    }
    context.setFillColor(gray(0.6))
    context.fill(CGRect(x: panelWidth - 1, y: toolbarHeight, width: 1, height: CGFloat(H)))
    context.setFillColor(gray(0.90))
    context.fill(CGRect(x: 0, y: CGFloat(H) - statusHeight, width: CGFloat(W), height: statusHeight))
    text(context, "Editing Part      MMGS      Fully Defined      Rebuild: 0.42 s", 12 * s, CGFloat(H) - 8 * s, 12 * s, gray(0.2))
}

func viewportBackground(_ context: CGContext) {
    let gradient = CGGradient(colorsSpace: space, colors: [rgb(0.74, 0.81, 0.90), rgb(0.95, 0.96, 0.98)] as CFArray, locations: [0, 1])!
    context.saveGState()
    context.clip(to: viewport)
    context.drawLinearGradient(gradient, start: CGPoint(x: 0, y: viewport.minY), end: CGPoint(x: 0, y: viewport.maxY), options: [])
    context.restoreGState()
}

// The model: a tube along a torus knot, as quads.
struct Vector { var x, y, z: Double }
func - (a: Vector, b: Vector) -> Vector { Vector(x: a.x - b.x, y: a.y - b.y, z: a.z - b.z) }
func + (a: Vector, b: Vector) -> Vector { Vector(x: a.x + b.x, y: a.y + b.y, z: a.z + b.z) }
func * (a: Vector, k: Double) -> Vector { Vector(x: a.x * k, y: a.y * k, z: a.z * k) }
func cross(_ a: Vector, _ b: Vector) -> Vector { Vector(x: a.y * b.z - a.z * b.y, y: a.z * b.x - a.x * b.z, z: a.x * b.y - a.y * b.x) }
func dot(_ a: Vector, _ b: Vector) -> Double { a.x * b.x + a.y * b.y + a.z * b.z }
func unit(_ a: Vector) -> Vector { let length = max(1e-9, dot(a, a).squareRoot()); return a * (1 / length) }

let around = 180, ring = 16
func knot(_ t: Double) -> Vector {
    let r = 2 + cos(3 * t) * 0.8
    return Vector(x: r * cos(2 * t), y: r * sin(2 * t), z: sin(3 * t) * 0.9)
}
var points: [[Vector]] = []
for i in 0..<around {
    let t = Double(i) / Double(around) * 2 * Double.pi
    let centre = knot(t)
    let tangent = unit(knot(t + 0.001) - centre)
    let side = unit(cross(tangent, Vector(x: 0, y: 0, z: 1)))
    let up = cross(tangent, side)
    var circle: [Vector] = []
    for j in 0..<ring {
        let a = Double(j) / Double(ring) * 2 * Double.pi
        circle.append(centre + side * (cos(a) * 0.42) + up * (sin(a) * 0.42))
    }
    points.append(circle)
}

func model(_ context: CGContext, angle: Double) {
    let tilt = 0.5
    let light = unit(Vector(x: 0.35, y: -0.55, z: 0.75))
    func view(_ p: Vector) -> Vector {
        let x = p.x * cos(angle) + p.z * sin(angle)
        let z = -p.x * sin(angle) + p.z * cos(angle)
        let y = p.y * cos(tilt) - z * sin(tilt)
        return Vector(x: x, y: y, z: p.y * sin(tilt) + z * cos(tilt))
    }
    let scale = Double(min(viewport.width, viewport.height)) * 0.60
    func project(_ p: Vector) -> CGPoint {
        let depth = 11.0 - p.z
        return CGPoint(x: Double(viewport.midX) + p.x / depth * scale * 2.6, y: Double(viewport.midY) + p.y / depth * scale * 2.6)
    }
    var quads: [(depth: Double, corners: [CGPoint], shade: Double)] = []
    let transformed = points.map { $0.map(view) }
    for i in 0..<around {
        for j in 0..<ring {
            let a = transformed[i][j], b = transformed[(i + 1) % around][j]
            let c = transformed[(i + 1) % around][(j + 1) % ring], d = transformed[i][(j + 1) % ring]
            let normal = unit(cross(b - a, d - a))
            if normal.z <= 0 { continue }
            let diffuse = max(0, dot(normal, light))
            let shine = pow(max(0, dot(normal, unit(light + Vector(x: 0, y: 0, z: 1)))), 24)
            quads.append((depth: (a.z + b.z + c.z + d.z) / 4, corners: [project(a), project(b), project(c), project(d)], shade: 0.28 + 0.62 * diffuse + 0.35 * shine))
        }
    }
    quads.sort { $0.depth < $1.depth }
    context.saveGState()
    context.clip(to: viewport)
    context.setLineWidth(0.7 * s)
    context.setLineJoin(.round)
    for quad in quads {
        let k = CGFloat(min(1.15, quad.shade))
        context.setFillColor(rgb(min(1, 0.56 * k), min(1, 0.63 * k), min(1, 0.74 * k)))
        context.setStrokeColor(gray(0.08, 0.55))
        context.beginPath()
        context.addLines(between: quad.corners)
        context.closePath()
        context.drawPath(using: .fillStroke)
    }
    context.restoreGState()
    text(context, "Ø84.00", viewport.minX + 40 * s, viewport.minY + 40 * s, 14 * s, gray(0.1))
    text(context, "*Isometric", viewport.minX + 20 * s, viewport.maxY - 16 * s, 12 * s, gray(0.2))
}

func write(_ context: CGContext, _ name: String, _ index: Int) {
    let pixels = context.data!.assumingMemoryBound(to: UInt8.self)
    var output = [UInt8](repeating: 0, count: W * H * 3 / 2)
    output.withUnsafeMutableBufferPointer { out in
        for y in 0..<H {
            let row = pixels + y * W * 4
            for x in 0..<W {
                let b = Int(row[x * 4]), g = Int(row[x * 4 + 1]), r = Int(row[x * 4 + 2])
                out[y * W + x] = UInt8(16 + (47 * r + 157 * g + 16 * b + 128) >> 8)
            }
        }
        let chroma = W * H
        for y in stride(from: 0, to: H, by: 2) {
            let row = pixels + y * W * 4, below = pixels + (y + 1) * W * 4
            for x in stride(from: 0, to: W, by: 2) {
                var r = 0, g = 0, b = 0
                for pixel in [row + x * 4, row + x * 4 + 4, below + x * 4, below + x * 4 + 4] {
                    b += Int(pixel[0]); g += Int(pixel[1]); r += Int(pixel[2])
                }
                r /= 4; g /= 4; b /= 4
                out[chroma + (y / 2) * W + x] = UInt8(clamping: 128 + (-26 * r - 87 * g + 112 * b + 128) >> 8)
                out[chroma + (y / 2) * W + x + 1] = UInt8(clamping: 128 + (112 * r - 102 * g - 10 * b + 128) >> 8)
            }
        }
    }
    let file = folder.appendingPathComponent(String(format: "%@_%dx%d_%03d.nv12", name, W, H, index))
    try! Data(output).write(to: file)
}

let modelCount = 120
let base = makeContext()
chrome(base, caret: false)
viewportBackground(base)
let baseImage = base.makeImage()!
func blitBase(_ context: CGContext) {
    context.saveGState()
    context.translateBy(x: 0, y: CGFloat(H))
    context.scaleBy(x: 1, y: -1)
    context.draw(baseImage, in: CGRect(x: 0, y: 0, width: W, height: H))
    context.restoreGState()
}
for index in 0..<modelCount {
    let context = makeContext()
    blitBase(context)
    model(context, angle: Double(index) / Double(modelCount) * 2 * Double.pi)
    write(context, "model", index)
}
for index in 0..<2 {
    let context = makeContext()
    chrome(context, caret: index == 1)
    viewportBackground(context)
    model(context, angle: 0)
    write(context, "still", index)
}

// The text page: 36 lines repeat, 72 pictures, half a line a picture.
let lineHeight = 18 * s
let words = ["let", "const", "function", "return", "if", "else", "for", "while", "await", "async", "import", "export", "struct", "impl", "match", "Some", "None", "Result", "Vec", "String", "self", "pub", "fn", "mut", "u32", "f64", "true", "false", "null", "index", "value", "buffer", "frame", "encoder", "stream", "session", "display", "width", "height", "bitrate"]
func codeLine(_ number: Int) -> [(String, CGColor)] {
    var seed = UInt64(truncatingIfNeeded: number &* 2654435761 &+ 12345)
    func next() -> Int { seed = seed &* 6364136223846793005 &+ 1442695040888963407; return Int(truncatingIfNeeded: seed >> 33) }
    var parts: [(String, CGColor)] = [(String(repeating: "    ", count: next() % 4), gray(0))]
    for _ in 0..<(4 + next() % 9) {
        let word = words[next() % words.count]
        let kind = next() % 5
        let color = kind == 0 ? rgb(0.62, 0.10, 0.55) : kind == 1 ? rgb(0.10, 0.35, 0.70) : kind == 2 ? rgb(0.70, 0.30, 0.05) : gray(0.12)
        parts.append((word + [" ", "(", ") ", " = ", ".", ", ", ": ", "; "][next() % 8], color))
    }
    return parts
}
for index in 0..<72 {
    let context = makeContext()
    chrome(context, caret: false)
    context.setFillColor(gray(1))
    context.fill(viewport)
    context.saveGState()
    context.clip(to: viewport)
    let offset = CGFloat(index) * lineHeight / 2
    let first = Int(offset / lineHeight)
    for row in 0...(Int(viewport.height / lineHeight) + 1) {
        let number = (first + row) % 36
        let y = viewport.minY + CGFloat(first + row + 1) * lineHeight - offset
        text(context, String(format: "%4d", number + 1), viewport.minX + 8 * s, y - 4 * s, 12 * s, gray(0.55), mono: true)
        var x = viewport.minX + 56 * s
        for (word, color) in codeLine(number) {
            text(context, word, x, y - 4 * s, 13 * s, color, mono: true)
            x += CGFloat(word.count) * 7.83 * s
        }
    }
    context.restoreGState()
    write(context, "scroll", index)
}
print("made \(modelCount) model, 2 still and 72 scroll pictures of \(W)x\(H) in \(folder.path)")
