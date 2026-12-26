// CodeBot Lock Probe: can a normal app of the logged-in user see and type on the lock screen of this Mac?
//
// The answer decides how remote desktop works on a locked Mac (README.md). The probe waits until the person at this
// Mac locks the screen, then takes pictures and types a few letters into the password field, deletes them, and writes
// the answer to ~/CodeBot-lock-probe. It never presses Return, sends nothing over the network and installs nothing.
// It captures and types the way CodeBot does: ScreenCaptureKit, and CoreGraphics events at the HID tap.

import AppKit
import CoreMedia
import IOKit.pwr_mgt
import ScreenCaptureKit

let folder = FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent("CodeBot-lock-probe")

var lines: [String] = []
func note(_ text: String) {
    let formatter = DateFormatter()
    formatter.dateFormat = "HH:mm:ss"
    lines.append("\(formatter.string(from: Date()))  \(text)")
    try? lines.joined(separator: "\n").appending("\n").write(to: folder.appendingPathComponent("log.txt"), atomically: true, encoding: .utf8)
}

func screenLocked() -> Bool {
    let session = CGSessionCopyCurrentDictionary() as? [String: Any]
    return session?["CGSSessionScreenIsLocked"] as? Bool ?? false
}

func pause(_ seconds: Double) async {
    try? await Task.sleep(nanoseconds: UInt64(seconds * 1_000_000_000))
}

/// Grey values of the picture at a fixed small size, to compare two pictures.
func greys(_ image: CGImage) -> [UInt8] {
    let width = 1280, height = 800
    var pixels = [UInt8](repeating: 0, count: width * height)
    pixels.withUnsafeMutableBytes { buffer in
        let context = CGContext(data: buffer.baseAddress, width: width, height: height, bitsPerComponent: 8, bytesPerRow: width,
                                space: CGColorSpaceCreateDeviceGray(), bitmapInfo: CGImageAlphaInfo.none.rawValue)
        context?.interpolationQuality = .medium
        context?.draw(image, in: CGRect(x: 0, y: 0, width: width, height: height))
    }
    return pixels
}

func save(_ image: CGImage, _ name: String) {
    let bitmap = NSBitmapImageRep(cgImage: image)
    try? bitmap.representation(using: .png, properties: [:])?.write(to: folder.appendingPathComponent("\(name).png"))
}

func isBlank(_ image: CGImage) -> Bool {
    let values = greys(image)
    guard let low = values.min(), let high = values.max() else { return true }
    return high - low < 8
}

/// Pixels that differ between two pictures, in the lower two thirds (the clock is in the top third).
func changed(_ first: CGImage, _ second: CGImage) -> Int {
    let a = greys(first), b = greys(second)
    return (1280 * 280..<1280 * 800).reduce(0) { count, index in abs(Int(a[index]) - Int(b[index])) > 24 ? count + 1 : count }
}

func picture() async -> CGImage? {
    do {
        let content = try await SCShareableContent.excludingDesktopWindows(false, onScreenWindowsOnly: true)
        guard let display = content.displays.first(where: { $0.displayID == CGMainDisplayID() }) ?? content.displays.first else {
            note("picture: the system reported no display")
            return nil
        }
        let filter = SCContentFilter(display: display, excludingWindows: [])
        let settings = SCStreamConfiguration()
        settings.width = 1280
        settings.height = max(2, 1280 * display.height / max(1, display.width))
        return try await SCScreenshotManager.captureImage(contentFilter: filter, configuration: settings)
    } catch {
        note("picture failed: \((error as NSError).domain) \((error as NSError).code) \(error.localizedDescription)")
        return nil
    }
}

/// CodeBot shows the screen from a stream, not from single pictures.
final class Counter: NSObject, SCStreamOutput, @unchecked Sendable {
    var frames = 0
    func stream(_ stream: SCStream, didOutputSampleBuffer sample: CMSampleBuffer, of type: SCStreamOutputType) {
        if type == .screen, CMSampleBufferGetImageBuffer(sample) != nil { frames += 1 }
    }
}

func streamFrames() async -> Int {
    let counter = Counter()
    do {
        let content = try await SCShareableContent.excludingDesktopWindows(false, onScreenWindowsOnly: true)
        guard let display = content.displays.first else { return 0 }
        let settings = SCStreamConfiguration()
        settings.width = 1280
        settings.height = 800
        let stream = SCStream(filter: SCContentFilter(display: display, excludingWindows: []), configuration: settings, delegate: nil)
        try stream.addStreamOutput(counter, type: .screen, sampleHandlerQueue: DispatchQueue(label: "frames"))
        try await stream.startCapture()
        for step in 0..<10 {
            move(to: step)
            await pause(0.3)
        }
        try await stream.stopCapture()
    } catch {
        note("stream failed: \(error.localizedDescription)")
    }
    return counter.frames
}

func move(to step: Int) {
    let bounds = CGDisplayBounds(CGMainDisplayID())
    let point = CGPoint(x: bounds.midX + CGFloat(step % 2 * 20 - 10), y: bounds.midY + bounds.height * 0.1)
    CGEvent(mouseEventSource: nil, mouseType: .mouseMoved, mouseCursorPosition: point, mouseButton: .left)?.post(tap: .cghidEventTap)
}

func key(_ code: CGKeyCode, shift: Bool = false) async {
    for down in [true, false] {
        let event = CGEvent(keyboardEventSource: nil, virtualKey: code, keyDown: down)
        event?.flags = shift ? .maskShift : []
        event?.post(tap: .cghidEventTap)
        await pause(0.03)
    }
    await pause(0.1)
}

var awake: [IOPMAssertionID] = []
/// Turns the display on and keeps it on, as CodeBot does for a viewer.
func wakeDisplay() {
    var user = IOPMAssertionID(0)
    IOPMAssertionDeclareUserActivity("CodeBot Lock Probe" as CFString, kIOPMUserActiveLocal, &user)
    var display = IOPMAssertionID(0)
    IOPMAssertionCreateWithName(kIOPMAssertionTypePreventUserIdleDisplaySleep as CFString, IOPMAssertionLevel(kIOPMAssertionLevelOn),
                                "CodeBot Lock Probe" as CFString, &display)
    awake += [user, display]
}

func releaseDisplay() {
    awake.forEach { IOPMAssertionRelease($0) }
    awake = []
}

/// One round: see the lock screen, type, see that it took the letters, delete them.
func round(_ name: String) async -> (sees: Bool, types: Bool) {
    wakeDisplay()
    await pause(3)
    guard screenLocked() else {
        note("\(name): the screen is not locked any more")
        return (false, false)
    }
    // Brings up the password field.
    move(to: 0)
    move(to: 1)
    await pause(1)
    await key(51) // Delete: opens the field and types nothing.
    await pause(2)
    guard let still = await picture() else { return (false, false) }
    await pause(1.5)
    guard let before = await picture() else { return (false, false) }
    save(before, "\(name)-1-before")
    let noise = changed(still, before) // What changes without input (a moving wallpaper).
    for _ in 0..<5 { await key(0) } // a a a a a
    await key(0, shift: true)
    await pause(1.5)
    guard let typed = await picture() else { return (false, false) }
    save(typed, "\(name)-2-typed")
    for _ in 0..<8 { await key(51) }
    await pause(1.5)
    guard let after = await picture() else { return (false, false) }
    save(after, "\(name)-3-deleted")
    let sees = !isBlank(before)
    let appeared = changed(before, typed), gone = changed(typed, after), left = changed(before, after)
    note("\(name): blank=\(!sees) changes without input=\(noise) by typing=\(appeared) by deleting=\(gone) left over=\(left)")
    let least = noise * 3 + 60
    return (sees, sees && appeared > least && gone > least)
}

func ask(_ title: String, _ text: String, _ buttons: [String]) -> Bool {
    NSApp.activate(ignoringOtherApps: true)
    let alert = NSAlert()
    alert.messageText = title
    alert.informativeText = text
    buttons.forEach { alert.addButton(withTitle: $0) }
    return alert.runModal() == .alertFirstButtonReturn
}

@MainActor
func run() async {
    try? FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)

    let record = CGPreflightScreenCaptureAccess()
    let control = AXIsProcessTrusted()
    if !record || !control {
        if !record { _ = CGRequestScreenCaptureAccess() }
        if !control { _ = AXIsProcessTrustedWithOptions([kAXTrustedCheckOptionPrompt.takeUnretainedValue() as String: true] as CFDictionary) }
        _ = ask("Two permissions are necessary",
                "Open System Settings > Privacy & Security. Turn on CodeBot Lock Probe in “Screen & System Audio Recording” and in “Accessibility”. Then open CodeBot Lock Probe again.",
                ["Quit"])
        return
    }

    guard ask("Test the lock screen",
              "1. Click Start.\n2. Lock the screen: Control + Command + Q.\n3. Do not touch this Mac. The test takes about 2 minutes. The screen goes dark once and comes back.\n4. Unlock the Mac when 3 minutes are over.\n\nThe test types a few letters into the password field and deletes them. It never presses Return.",
              ["Start", "Cancel"]) else { return }

    lines = []
    note("macOS \(ProcessInfo.processInfo.operatingSystemVersionString)")
    note("waiting for the lock screen")
    var waited = 0.0
    while !screenLocked() && waited < 180 {
        await pause(1)
        waited += 1
    }
    var result: [String] = []
    if !screenLocked() {
        result = ["NOT TESTED: the screen was not locked within 3 minutes. Open the probe again."]
    } else {
        note("the screen is locked")
        await pause(5)
        let first = await round("locked")
        let frames = screenLocked() ? await streamFrames() : 0
        note("stream frames on the lock screen: \(frames)")

        // The display is off: the usual state when somebody connects from far away.
        releaseDisplay()
        note("turning the display off")
        let off = Process()
        off.executableURL = URL(fileURLWithPath: "/usr/bin/pmset")
        off.arguments = ["displaysleepnow"]
        try? off.run()
        off.waitUntilExit()
        await pause(20)
        note("display asleep: \(CGDisplayIsAsleep(CGMainDisplayID()) != 0)")
        let second = await round("after-display-off")
        releaseDisplay()

        func yes(_ value: Bool) -> String { value ? "YES" : "NO" }
        result = [
            "Lock screen visible:                 \(yes(first.sees))",
            "Lock screen takes typing:            \(yes(first.types))",
            "Live stream of the lock screen:      \(yes(frames > 0)) (\(frames) frames)",
            "Visible after the display was off:   \(yes(second.sees))",
            "Typing after the display was off:    \(yes(second.types))",
            "",
            first.sees && first.types && frames > 0 && second.sees && second.types
                ? "RESULT: GOOD. CodeBot itself can show the lock screen. No extra helper is necessary."
                : "RESULT: NOT COMPLETE. Send this whole folder to the developer.",
        ]
    }
    let text = result.joined(separator: "\n") + "\n"
    try? text.write(to: folder.appendingPathComponent("RESULT.txt"), atomically: true, encoding: .utf8)
    note("done")
    while screenLocked() { await pause(2) }
    NSWorkspace.shared.open(folder)
    _ = ask("The test is done", text, ["OK"])
}

let app = NSApplication.shared
app.setActivationPolicy(.regular)
Task { @MainActor in
    await run()
    NSApp.terminate(nil)
}
app.run()
