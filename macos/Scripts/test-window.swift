#!/usr/bin/env swift
// Run a private copy of the packaged app. No test-only switches in the app,
// global keystrokes, user-chosen transfer paths, or changes to accessibility settings.
import AppKit
import ApplicationServices
import Carbon.HIToolbox

struct Failure: Error, CustomStringConvertible {
    let description: String
    init(_ message: String) { description = message }
}

func require(_ condition: Bool, _ message: String) throws {
    if !condition { throw Failure(message) }
}

func wait(_ message: String, seconds: Double = 10, until ready: () -> Bool) throws {
    let deadline = ProcessInfo.processInfo.systemUptime + seconds
    while !ready() {
        if ProcessInfo.processInfo.systemUptime > deadline { throw Failure("Timed out waiting for \(message)") }
        RunLoop.current.run(until: Date(timeIntervalSinceNow: 0.025))
    }
}

extension AXUIElement {
    func attribute(_ key: String) -> CFTypeRef? {
        var result: CFTypeRef?
        return AXUIElementCopyAttributeValue(self, key as CFString, &result) == .success ? result : nil
    }

    func boundsOnScreen() throws -> CGRect {
        var origin = CGPoint.zero, size = CGSize.zero
        guard let p = attribute(kAXPositionAttribute), let s = attribute(kAXSizeAttribute),
              CFGetTypeID(p) == AXValueGetTypeID(), CFGetTypeID(s) == AXValueGetTypeID(),
              AXValueGetValue(p as! AXValue, .cgPoint, &origin), AXValueGetValue(s as! AXValue, .cgSize, &size),
              size.width > 0, size.height > 0 else { throw Failure("Missing geometry for \(id)") }
        return CGRect(origin: origin, size: size)
    }

    var id: String { attribute(kAXIdentifierAttribute) as? String ?? "" }
    var help: String { attribute(kAXHelpAttribute) as? String ?? "" }
    var children: [AXUIElement] { attribute(kAXChildrenAttribute) as? [AXUIElement] ?? [] }
    var role: String { attribute(kAXRoleAttribute) as? String ?? "" }
    var text: String {
        [kAXTitleAttribute, kAXDescriptionAttribute, kAXValueAttribute].compactMap {
            attribute($0) as? String
        }.joined(separator: " ")
    }

    func find(_ name: String) -> AXUIElement? {
        // Accessibility children can lead back to an element already seen.
        // Walk each element once, preserving depth-first order.
        var pending = [self]
        var seen = Set<AXUIElement>()
        while let element = pending.popLast() {
            guard seen.insert(element).inserted else { continue }
            let identifier = element.id
            if identifier == name { return element }
            // Do not ask SwiftUI to materialize thousands of offscreen rows.
            if identifier == "review.changes" || identifier == "log.entries" { continue }
            if identifier.hasSuffix(".files") && !name.hasPrefix(identifier.dropLast(5) + "item.") { continue }
            pending.append(contentsOf: element.children.reversed())
        }
        return nil
    }

    func containsPreviewText(_ expected: String) -> Bool {
        var pending = [self]
        var seen = Set<AXUIElement>()
        while let element = pending.popLast() {
            guard seen.insert(element).inserted else { continue }
            if element.role == kAXTextAreaRole {
                if element.text.contains(expected) { return true }
            } else {
                pending.append(contentsOf: element.children.reversed())
            }
        }
        return false
    }

    func press() throws {
        try require((attribute(kAXEnabledAttribute) as? Bool) != false, "\(id) is disabled")
        try require(AXUIElementPerformAction(self, kAXPressAction as CFString) == .success, "Cannot press \(id)")
    }

    func openFolder() throws {
        var actions: CFArray?
        AXUIElementCopyActionNames(self, &actions)
        guard let open = (actions as? [String])?.first(where: { $0.hasPrefix("Name:Open folder") }) else {
            throw Failure("The VoiceOver Open folder action is missing")
        }
        try require(AXUIElementPerformAction(self, open as CFString) == .success, "Cannot open test folder")
    }

    func fill(_ value: String) throws {
        try require(AXUIElementSetAttributeValue(self, kAXValueAttribute as CFString, value as CFString) == .success,
                    "Cannot edit \(id)")
    }
}

struct Window {
    let process: NSRunningApplication
    let app: AXUIElement

    var active: Bool { app.attribute(kAXFrontmostAttribute) as? Bool == true }
    var main: AXUIElement? { (app.attribute(kAXWindowsAttribute) as? [AXUIElement])?.first }
    var focus: String {
        guard let element = app.attribute(kAXFocusedUIElementAttribute),
              CFGetTypeID(element) == AXUIElementGetTypeID() else { return "" }
        let focused = element as! AXUIElement
        if focused.id.isEmpty, focused.attribute(kAXRoleAttribute) as? String == kAXTextFieldRole {
            // AppKit sometimes exposes its field editor instead of the only active field.
            return ["review.filter", "left.address", "right.address"].first { main?.find($0) != nil } ?? ""
        }
        return focused.id
    }

    func element(_ name: String, containing expected: String = "", seconds: Double = 10) throws -> AXUIElement {
        var result: AXUIElement?
        try wait("\(name) \(expected)", seconds: seconds) {
            guard let item = main?.find(name), expected.isEmpty || item.text.contains(expected) else { return false }
            result = item
            return true
        }
        guard let result else { throw Failure("Missing \(name)") }
        return result
    }

    func key(_ code: Int, _ flags: CGEventFlags = [], focus target: String? = nil) throws {
        // Accessibility focus in the test window can outlive activation of
        // the app. Address only this process, never the global event stream.
        try require(main != nil && !process.isTerminated, "The test window closed")
        for down in [true, false] {
            guard let key = CGEvent(keyboardEventSource: nil, virtualKey: CGKeyCode(code), keyDown: down) else {
                throw Failure("Cannot create key event")
            }
            key.flags = flags
            key.postToPid(process.processIdentifier)
        }
        if let target {
            do { try wait("focus on \(target)") { focus == target } }
            catch {
                if !active { throw Failure("PairSync lost focus. Keep the test window active and retry.") }
                throw error
            }
        }
    }

    /// Exercise the packaged app's named quick action. ViewTests sends
    /// actual click events with and without Option through AppKit.
    func quickSync(_ mode: String, title: String) throws {
        let button = try element("sync.preview", containing: title)
        var actions: CFArray?
        AXUIElementCopyActionNames(button, &actions)
        guard let quick = (actions as? [String])?.first(where: { $0.hasPrefix("Name:\(mode) Now") }) else {
            throw Failure("Missing \(mode) Now accessibility action")
        }
        try require(button.attribute(kAXEnabledAttribute) as? Bool == true &&
                    AXUIElementPerformAction(button, quick as CFString) == .success, "Cannot start \(mode) Now")
    }

    func submitHost(_ address: String) throws {
        try key(kVK_ANSI_K, [.maskCommand, .maskShift], focus: "left.address")
        let field = try element("left.address")
        try field.fill(address)
        let button = try element("left.connect")
        try wait("a valid SSH edit") {
            field.attribute(kAXValueAttribute) as? String == address &&
                button.attribute(kAXEnabledAttribute) as? Bool == true
        }
        try key(kVK_Return)
    }

    func measure(_ label: String, _ work: () throws -> Void) rethrows {
        FileHandle.standardError.write(Data("Testing • \(label)\n".utf8))
        let start = ProcessInfo.processInfo.systemUptime
        try work()
        let elapsed = (ProcessInfo.processInfo.systemUptime - start) * 1_000
        var info = proc_taskinfo()
        proc_pidinfo(process.processIdentifier, PROC_PIDTASKINFO, 0, &info, Int32(MemoryLayout.size(ofValue: info)))
        print(String(format: "%7.0f ms  %4lld MB RSS  %@", elapsed, info.pti_resident_size / 1_000_000, label))
    }
}

// With an explicitly supplied peer, create one private, uniquely named source
// visible in its initial SSH listing. The destination is always a local fixture.
struct Peer {
    let name: String
    let folder = "000-PairSync-\(UUID())"

    func run(_ command: String) throws -> String {
        let ssh = Process()
        let output = Pipe()
        ssh.executableURL = URL(fileURLWithPath: "/usr/bin/ssh")
        ssh.arguments = ["-o", "BatchMode=yes", "-o", "StrictHostKeyChecking=yes", "-o", "UpdateHostKeys=no",
                         "-o", "ClearAllForwardings=yes", "-o", "ConnectTimeout=10", name, command]
        ssh.standardInput = FileHandle.nullDevice
        ssh.standardOutput = output
        try ssh.run()
        let data = output.fileHandleForReading.readDataToEndOfFile()
        ssh.waitUntilExit()
        try require(ssh.terminationStatus == 0, "SSH fixture failed")
        return String(decoding: data, as: UTF8.self)
    }

    func create() throws -> String {
        try require(!name.isEmpty && !name.hasPrefix("-") &&
                    name.allSatisfy { $0.isLetter || $0.isNumber || "._-+%@".contains($0) }, "Invalid test peer")
        let path = try run("umask 077 && mkdir \(folder) && cd \(folder) && printf added > Add.txt && printf updated > Report && pwd")
        return String(path.dropLast())
    }

    func verify() throws {
        _ = try run("cd \(folder) && test \"$(cat Add.txt)\" = added && test \"$(cat Report)\" = updated")
    }

    func clean() throws {
        _ = try run("unlink \(folder)/Add.txt && unlink \(folder)/Report && rmdir \(folder)")
    }
}

struct Fixture {
    let home = FileManager.default.temporaryDirectory.resolvingSymlinksInPath()
        .appendingPathComponent("PairSync-window-\(UUID())", isDirectory: true)
    let large: Bool
    let streaming: Bool
    let peer: Peer?
    var source: URL { home.appendingPathComponent("1-Input") }
    var target: URL { home.appendingPathComponent("2-Output") }
    var before: [String: String] { large ? [".hidden": "keep"] : ["Report": "old", "Trash": "obsolete"] }
    var incoming: [String: String] {
        if !large && !streaming { return ["Add.txt": "added", "Report": "updated"] }
        return Dictionary(uniqueKeysWithValues: (0..<10_000).map {
            (String(format: "Source %05d.txt", $0), "Row \($0)\n")
        })
    }

    func prepare(_ files: [String: String]) throws {
        let input = streaming ? source.appendingPathComponent("Code") : source
        for (url, entries) in [(input, files), (target, before)] {
            try FileManager.default.createDirectory(at: url, withIntermediateDirectories: true,
                                                    attributes: [.posixPermissions: 0o700])
            for (name, value) in entries {
                try value.write(to: url.appendingPathComponent(name), atomically: false, encoding: .utf8)
            }
        }
    }

    func check(_ directory: URL, _ expected: [String: String]) throws {
        let paths = try FileManager.default.contentsOfDirectory(atPath: directory.path)
        try require(Set(paths) == Set(expected.keys), "Unexpected files in \(directory.lastPathComponent)")
        for path in paths {
            let data = try Data(contentsOf: directory.appendingPathComponent(path))
            try require(data == expected[path].map { Data($0.utf8) }, "Unexpected contents of \(path)")
        }
    }

    func exercise(_ ui: Window, files: [String: String], peerPath: String?) throws {
        let commandShift: CGEventFlags = [.maskCommand, .maskShift]
        let commandOption: CGEventFlags = [.maskCommand, .maskAlternate]
        let from = peer.map { "\($0.name):\(peerPath ?? "")" } ?? "This Mac:\(source.path)"
        let to = "This Mac:\(target.path)"
        let recovery = home.appendingPathComponent("Library/Application Support/PairSync/Recovery")
        ui.process.activate()
        try wait("activation") { ui.active }
        for side in ["left", "right"] {
            try wait("the isolated home in the \(side) pane") {
                ui.main?.find("\(side).host")?.help == "This Mac:\(home.path)"
            }
        }
        try require(!FileManager.default.fileExists(atPath: recovery.path), "Recovery is not isolated")
        try require(try ui.element("review.quickMode").attribute(kAXValueAttribute) as? Bool == true,
                    "Quick Mode should default on")
        try require(try ui.element("review.deleteExtras").attribute(kAXValueAttribute) as? Bool == false,
                    "Delete Extras should default off")
        if !large && !streaming {
            try ui.measure("Update menu and automatic checks") {
                func updateCommand() -> AXUIElement? {
                    guard let bar = ui.app.attribute(kAXMenuBarAttribute),
                          CFGetTypeID(bar) == AXUIElementGetTypeID() else { return nil }
                    let items = (bar as! AXUIElement).children.first { $0.text == "PairSync" }?.children.first?.children ?? []
                    return items.first { $0.text == "Check for Updates…" }
                }
                try wait("the enabled update command", seconds: 4) {
                    updateCommand()?.attribute(kAXEnabledAttribute) as? Bool == true
                }
                try ui.key(kVK_ANSI_Comma, .maskCommand)
                defer { if ui.main?.find("settings.automaticChecks") != nil { try? ui.key(kVK_Return) } }
                func automatic() -> Bool? {
                    ui.main?.find("settings.automaticChecks")?.attribute(kAXValueAttribute) as? Bool
                }
                try ui.element("settings.tab.Updates").press()
                _ = try ui.element("settings.automaticChecks")
                try require(automatic() == true, "Automatic update checks should default on")
                try ui.element("settings.automaticChecks").press()
                try wait("disabling automatic checks") { automatic() == false }
                try ui.element("settings.automaticChecks").press()
                try wait("enabling automatic checks") { automatic() == true }
                try ui.key(kVK_Return)
                try wait("closing Settings") { ui.main?.find("settings.automaticChecks") == nil }
            }
            _ = try ui.element("chooseDestination")
            try ui.measure("Settings tabs and Escape") {
                try ui.element("settings").press()
                _ = try ui.element("settings.theme")
                _ = try ui.element("settings.showKeyboardFocus")
                let confirm = try ui.element("settings.confirmNewCopies")
                try require(confirm.attribute(kAXValueAttribute) as? Bool == true, "Copy confirmation should default on")
                _ = try ui.element("settings.viewSize")
                try ui.element("settings.tab.Sync").press()
                _ = try ui.element("settings.quickMode")
                _ = try ui.element("settings.verifyContents")
                _ = try ui.element("settings.keepSelection")
                try ui.element("settings.tab.Shortcuts").press()
                try ui.element("settings.tab.About").press()
                try ui.element("settings.tab.General").press()
                _ = try ui.element("settings.viewSize")
                try ui.key(kVK_Escape, focus: "settings")
            }
            try ui.measure("System, Light and Dark on the first menu") {
                let menu = try ui.element("appearance")
                try menu.press()
                try wait("direct appearance choices") {
                    let choices = menu.children.first { $0.role == kAXMenuRole }?.children
                        .filter { $0.role == kAXMenuItemRole && !$0.text.isEmpty }
                    return choices?.map(\.text) == ["System", "Light", "Dark"]
                }
                try ui.key(kVK_Escape)
            }
        }
        try ui.measure("SSH field, invalid address and Escape") {
            // Exercise validation without relying on the network's DNS behavior.
            try ui.submitHost("a host with spaces")
            _ = try ui.element("left.issue", containing: "Check the SSH address")
            try wait("SSH error focus to return to the field") { ui.focus == "left.address" }
            try ui.key(kVK_Escape, focus: "left.files")
        }
        try ui.key(kVK_ANSI_2, .maskCommand, focus: "right.files")
        try ui.key(kVK_DownArrow)
        try ui.key(kVK_Return)
        try wait("opening the local destination") { ui.main?.find("right.host")?.help == to }
        try ui.measure("Open \(files.count) source files") {
            if let peer {
                try ui.submitHost(peer.name)
                try ui.element("left.item.\(peer.folder)", seconds: 30).openFolder()
            } else {
                try ui.key(kVK_ANSI_1, .maskCommand, focus: "left.files")
                try ui.key(kVK_Return)
            }
            try wait("opening the test source") { ui.main?.find("left.host")?.help == from }
            let count = streaming ? "1 item" : "\(files.count.formatted()) items"
            _ = try ui.element("left.count", containing: count, seconds: 30)
        }

        if streaming {
            _ = try ui.element("left.item.Code")
            try ui.key(kVK_ANSI_1, .maskCommand, focus: "left.files")
            try ui.key(kVK_Space)
            _ = try ui.element("left.selected", containing: "1 selected")
            try ui.element("sync.preview", containing: "Copy 1 item…").press()
            try require(try ui.element("copy.from").help == from && ui.element("copy.to").help == to,
                        "Unexpected folder Copy endpoints")
            try check(target, before)
            let apply = try ui.element("copy.apply")
            let start = ProcessInfo.processInfo.systemUptime
            try apply.press()
            let pressed = ProcessInfo.processInfo.systemUptime - start
            let activity = try ui.element("activity")
            let first = ProcessInfo.processInfo.systemUptime - start
            let firstTitle = activity.text
            if !firstTitle.contains("Copying while scanning") {
                _ = try ui.element("activity", containing: "Copying while scanning")
            }
            let streamingAt = ProcessInfo.processInfo.systemUptime - start
            let progress = try ui.element("transfer.bytes", containing: "scanned")
            try require(!progress.text.contains("%"), "Unknown total has a percentage")
            _ = try ui.element("result.title", containing: "Copy completed", seconds: 90)
            _ = try ui.element("result.detail", containing: "\((files.count + 1).formatted()) items copied")
            _ = try ui.element("right.item.Code")
            let listed = ProcessInfo.processInfo.systemUptime - start
            try require(ui.main?.find("left.selected") == nil, "Folder Copy left the source checked")
            let receipts = try FileManager.default.contentsOfDirectory(atPath: recovery.path)
            try require(receipts.filter { $0.hasPrefix(".whisk-complete-") }.count == 1, "Missing Copy receipt")
            try check(source.appendingPathComponent("Code"), files)
            try check(target.appendingPathComponent("Code"), files)
            let names = try FileManager.default.contentsOfDirectory(atPath: target.path)
            try require(Set(names) == Set(before.keys).union(["Code"]), "Unexpected destination entries")
            for (name, value) in before {
                let data = try Data(contentsOf: target.appendingPathComponent(name))
                try require(data == Data(value.utf8), "Copy changed \(name)")
            }
            print(String(format: "Accessibility • press returned %.0f ms, activity %.0f ms, streaming %.0f ms, destination listed %.0f ms",
                         pressed * 1000, first * 1000, streamingAt * 1000, listed * 1000))
            return
        }

        try ui.key(kVK_ANSI_1, .maskCommand, focus: "left.files")
        try ui.key(kVK_Space)
        _ = try ui.element("left.selected", containing: "1 selected")
        try ui.key(kVK_Space)
        try wait("clearing the selection") { ui.main?.find("left.selected") == nil }
        if !large {
            try ui.measure("View size shortcuts preserve the selection") {
                func rowHeight() -> CGFloat {
                    guard let size = ui.main?.find("left.item.Add.txt")?.attribute(kAXSizeAttribute),
                          CFGetTypeID(size) == AXValueGetTypeID() else { return 0 }
                    var value = CGSize.zero
                    return AXValueGetValue(size as! AXValue, .cgSize, &value) ? value.height : 0
                }
                try ui.key(kVK_Space)
                _ = try ui.element("left.selected", containing: "1 selected")
                // macOS preferences can outlive the disposable home. Exercise
                // the full range even when the installed app uses smaller rows.
                let original = rowHeight()
                try require(original > 0, "Missing row bounds")
                var sizes = [original]
                while rowHeight() < 31 && sizes.count < 3 {
                    let current = rowHeight()
                    try ui.key(kVK_ANSI_Equal, commandShift)
                    try wait("enlarging the initial rows") { rowHeight() > current }
                    sizes.append(rowHeight())
                }
                let large = rowHeight()
                try ui.key(kVK_ANSI_Minus, .maskCommand)
                try wait("medium rows") { (1..<large).contains(rowHeight()) }
                let medium = rowHeight()
                try ui.key(kVK_ANSI_Minus, .maskCommand)
                try wait("small rows") { (1..<medium).contains(rowHeight()) }
                _ = try ui.element("left.selected", containing: "1 selected")
                try ui.key(kVK_ANSI_Equal, commandShift)
                try wait("medium rows again") { rowHeight() == medium }
                try ui.key(kVK_ANSI_Equal, commandShift)
                try wait("large rows again") { rowHeight() == large }
                for height in sizes.dropLast().reversed() {
                    try ui.key(kVK_ANSI_Minus, .maskCommand)
                    try wait("restoring the original view size") { rowHeight() == height }
                }
                try require(rowHeight() == original, "View size changed during the test")
                _ = try ui.element("left.selected", containing: "1 selected")
                try ui.key(kVK_Space)
                try wait("clearing after resizing") { ui.main?.find("left.selected") == nil }
            }
            try ui.measure("One action and a lightweight Copy confirmation") {
                try require(ui.main?.find("preview.Mirror") == nil && ui.main?.find("preview.Update") == nil,
                            "The old mode buttons are still exposed")
                try ui.key(kVK_Space)
                try ui.element("sync.preview", containing: "Copy 1 item").press()
                _ = try ui.element("copy.title", containing: "Copy 1 new item")
                try require(try ui.element("copy.from").help == from && ui.element("copy.to").help == to,
                            "Copy endpoints differ from the browser")
                try ui.element("copy.dontAskAgain").press()
                try ui.key(kVK_Escape, focus: "sync.preview")
                try check(target, before)
                try ui.element("sync.preview").press()
                try ui.element("copy.cancel").press()
                try wait("dismissing copy") { ui.main?.find("copy.title") == nil }
                try ui.key(kVK_ANSI_1, .maskCommand, focus: "left.files")
                try ui.key(kVK_Space)
                try wait("clearing copy selection") { ui.main?.find("left.selected") == nil }
            }
            try ui.measure("Quick Look and range selection") {
                try ui.key(kVK_ANSI_Y, .maskCommand)
                _ = try ui.element("quicklook.name", containing: "Add.txt")
                _ = try ui.element("quicklook.close", containing: "Done")
                try wait("the file contents in Quick Look") {
                    ui.main?.children.first(where: { $0.role == kAXSheetRole })?.containsPreviewText("added") == true
                }
                try ui.key(kVK_Escape, focus: "left.files")
                try require(ui.main?.find("left.selected") == nil, "Quick Look selected a file")
                try ui.key(kVK_DownArrow, .maskShift)
                _ = try ui.element("left.selected", containing: "2 selected")
                try ui.key(kVK_UpArrow, .maskShift)
                _ = try ui.element("left.selected", containing: "1 selected")
                try ui.key(kVK_ANSI_A, .maskCommand)
                _ = try ui.element("left.selected", containing: "2 selected")
                try ui.key(kVK_ANSI_N, commandShift)
                try wait("clearing the range") { ui.main?.find("left.selected") == nil }
            }
        }
        if large {
            try ui.measure("Jump to last and first rows and select both") {
                try ui.key(kVK_End)
                try ui.key(kVK_Space)
                _ = try ui.element("left.selected", containing: "1 selected")
                try ui.key(kVK_Home)
                try ui.key(kVK_Space)
                _ = try ui.element("left.selected", containing: "2 selected")
            }
        }
        try ui.measure("Select all") {
            try ui.key(kVK_ANSI_A, commandShift)
            _ = try ui.element("left.selected", containing: "\(files.count.formatted()) selected")
        }
        if !large {
            // Review the whole folder to include an optional deletion.
            try ui.key(kVK_ANSI_N, commandShift)
            try wait("deselecting all") { ui.main?.find("left.selected") == nil }
            func checkMachineNames(receiving: String) throws {
                _ = try ui.element("left.machine", containing: peer?.name ?? "This Mac")
                _ = try ui.element("right.machine", containing: "This Mac")
                _ = try ui.element(receiving + ".machine", containing: "To · ")
                let sending = receiving == "left" ? "right" : "left"
                let label = try ui.element(sending + ".machine")
                try require(!label.text.contains("To · "), "Both panes marked as receiving")
            }
            try checkMachineNames(receiving: "right")
            try ui.element("arrow.left").press()
            _ = try ui.element("arrow.left", containing: "Right to left")
            _ = try ui.element("sync.preview", containing: "Right to left")
            _ = try ui.element("right.pane", containing: "source")
            try checkMachineNames(receiving: "left")
            try ui.element("arrow.right").press()
            _ = try ui.element("arrow.right", containing: "Left to right")
            _ = try ui.element("sync.preview", containing: "Left to right")
            try checkMachineNames(receiving: "right")

            try ui.measure("Whole-folder prompt and safe default") {
                try ui.key(kVK_ANSI_S, commandShift)
                _ = try ui.element("folder.title", containing: "entire folder")
                _ = try ui.element("folder.warning", containing: "Sync can overwrite matching files")
                try require(ui.main?.find("review.filter") == nil, "The prompt was bypassed")
                try ui.key(kVK_Return, focus: "sync.preview")
                try require(ui.main?.find("review.filter") == nil, "Return confirmed the entire folder")
                try ui.key(kVK_ANSI_S, commandOption)
                _ = try ui.element("folder.warning", containing: "Extra items stay")
                try require(try ui.element("folder.from").help == to && ui.element("folder.to").help == from,
                            "The prompt swapped the reverse endpoints")
                try ui.key(kVK_Escape, focus: "sync.preview")
                for (modifiers, source, destination) in [(commandShift, from, to), (commandOption, to, from)] {
                    try ui.key(kVK_ANSI_F, modifiers)
                    _ = try ui.element("folder.title", containing: "Preview the entire folder")
                    _ = try ui.element("folder.warning", containing: "Extra items stay")
                    try require(try ui.element("folder.from").help == source && ui.element("folder.to").help == destination,
                                "Unexpected endpoints for the directional preview shortcut")
                    try ui.key(kVK_Escape, focus: "sync.preview")
                }
                try check(target, before)
            }
            try ui.measure("Preview action and guarded quick sync") {
                try ui.element("arrow.right").press()
                _ = try ui.element("sync.preview", containing: "Sync Folder")
                try ui.element("sync.preview").press()
                _ = try ui.element("folder.title", containing: "Preview the entire folder")
                try ui.key(kVK_Escape, focus: "sync.preview")
                try wait("returning to the browser") { ui.main?.find("folder.title") == nil }
                try ui.quickSync("Sync", title: "Sync Folder")
                _ = try ui.element("folder.title", containing: "Sync the entire folder now")
                _ = try ui.element("folder.warning", containing: "immediately")
                try require(try ui.element("folder.from").help == from && ui.element("folder.to").help == to,
                            "Refusing to quick sync unexpected endpoints")
                try ui.key(kVK_Escape, focus: "sync.preview")
                try check(target, before)
                try require(!FileManager.default.fileExists(atPath: recovery.path), "Quick sync bypassed consent")
            }
        }

        let totalBytes = files.values.reduce(Int64(0)) { $0 + Int64($1.utf8.count) }
        // The small fixture is measured in bytes and the large one in whole kB.
        let size = large ? "\(Int((Double(totalBytes) / 1000).rounded()))kB" : "\(totalBytes)B"
        func review(deleting: Bool = false) throws {
            try ui.key(kVK_ANSI_S, commandShift)
            if !large {
                _ = try ui.element("folder.warning", containing: deleting ? "Delete Extras is on" : "Extra items stay")
                try require(try ui.element("folder.from").help == from && ui.element("folder.to").help == to,
                            "Refusing to preview unexpected endpoints")
                try ui.element("folder.preview").press()
            }
            try wait("focus on review.filter", seconds: 30) { ui.focus == "review.filter" }
            let title = try ui.element("review.title", containing: "Left to right")
            try require(title.text.contains("Sync preview"), "Missing Sync heading")
            let tally = try ui.element("review.size", containing: "\(size)  ·  \((files.count + (deleting ? 1 : 0)).formatted()) changes")
            try require(tally.help.contains("\(totalBytes.formatted()) bytes"), "Missing exact preview size")
            try require(try ui.element("review.from").help == from && ui.element("review.to").help == to,
                        "Refusing to confirm unexpected endpoints")
            if !large {
                func layout() throws -> [CGRect] {
                    guard let sheet = ui.main?.children.first(where: { $0.role == kAXSheetRole }) else {
                        throw Failure("Missing review sheet")
                    }
                    return try [sheet, ui.element("review.cancel"), ui.element("review.apply")].map { try $0.boundsOnScreen() }
                }
                let quiet = try ui.element("review.quiescent")
                let apply = try ui.element("review.apply")
                try require(apply.attribute(kAXEnabledAttribute) as? Bool == false, "Missing no-writers confirmation")
                _ = try ui.element("review.warning", containing: "bypass the Trash")
                try quiet.press()
                if !deleting {
                    try require(ui.main?.find("review.deletions") == nil, "Unexpected deletion approval")
                    try check(target, before)
                    return
                }
                let checkbox = try ui.element("review.deletions", containing: "Delete the reviewed item, even if hidden.")
                try require(checkbox.attribute(kAXValueAttribute) as? Bool == false, "Deletion approval must start unchecked")
                try require(apply.attribute(kAXEnabledAttribute) as? Bool == false, "Missing deletion approval")
                let initial = try layout()
                for approved in [true, false, true] {
                    try checkbox.press()
                    try wait("deletion approval") { apply.attribute(kAXEnabledAttribute) as? Bool == approved }
                    let current = try layout()
                    try require(initial == current, "Deletion approval moved the sheet or buttons. \(initial) → \(current)")
                }
                _ = try ui.element("review.apply", containing: "Sync & Delete 1")
                try check(target, before)
            } else {
                try require(ui.main?.find("review.deletions") == nil, "Off-scope extras were offered for deletion")
            }
        }
        try ui.measure("Sync preview and fixed checkbox layout") { try review() }
        if !large {
            try ui.key(kVK_Tab)
            try wait("leaving the filter field") { ui.focus != "review.filter" }
            try ui.key(kVK_ANSI_F, .maskCommand, focus: "review.filter")
        }
        try ui.measure("Filter to one matching path") {
            let field = try ui.element("review.filter")
            if large {
                var timings = [Double]()
                // Alternate partial and full pages. An unchanged count can
                // pass the wait before SwiftUI even starts filtering.
                var previous = min(files.count, 256)
                for query in ["000", "0", "0000", "00", "00004", "9", "999", "99", "9999"] {
                    let shown = min(files.keys.filter { $0.contains(query) }.count, 256)
                    try require(shown != previous, "Filter \(query) cannot distinguish the preceding page")
                    let start = ProcessInfo.processInfo.systemUptime
                    try field.fill(query)
                    try wait("filter \(query)") {
                        guard let text = ui.main?.find("review.matches")?.text else { return false }
                        return text.trimmingCharacters(in: .whitespaces).hasPrefix("\(shown.formatted()) shown · Page 1")
                    }
                    timings.append((ProcessInfo.processInfo.systemUptime - start) * 1_000)
                    previous = shown
                }
                print(String(format: "Nine verified searches • median %.0f ms, slowest %.0f ms",
                             timings.sorted()[4], timings.max() ?? 0))
            } else {
                try field.fill("Report")
            }
            _ = try ui.element("review.matches", containing: "1 shown")
            _ = try ui.element("review.scopeNotice", containing: "changes will apply")
            let tally = try ui.element("review.size", containing: "\(size)  ·  \(files.count.formatted()) changes")
            try require(tally.help.contains("\(totalBytes.formatted()) bytes"), "Missing exact preview size")
        }
        try ui.key(kVK_Escape, focus: "sync.preview")
        try check(source, files)
        try peer?.verify()
        try check(target, before)
        try require(!FileManager.default.fileExists(atPath: recovery.path), "Cancelling created recovery files")
        print("Cancel left both folders unchanged and returned focus to Sync")

        try ui.element("toggleLog", containing: "Show Log").press()
        _ = try ui.element("log.follow")
        if !large {
            try review()
            // The main window has the same toggle, disabled behind the sheet.
            guard let sheet = ui.main?.children.first(where: { $0.role == kAXSheetRole }),
                  let toggle = sheet.find("review.deleteExtras") else {
                throw Failure("Missing Delete Extras in the review sheet")
            }
            try toggle.press()
            try wait("invalidating review") { ui.main?.find("review.filter") == nil }
            try check(target, before)
        }
        try review(deleting: !large)
        try ui.measure("Sync with live log") {
            try ui.element("review.apply").press()
            _ = try ui.element("status", containing: "Sync completed", seconds: 180)
            _ = try ui.element("result.title", containing: "Sync completed")
            _ = try ui.element("result.detail", containing: target.lastPathComponent)
            _ = try ui.element("toggleLog", containing: "Hide Log")
            try require(try FileManager.default.contentsOfDirectory(atPath: recovery.path).contains {
                $0.hasPrefix(".whisk-complete-")
            }, "No completed Whisk receipt in isolated recovery")
            try require(ui.main?.find("left.selected") == nil, "Successful sync left source items checked")
        }
        try check(target, large ? files.merging(before) { _, old in old } : files)
        try ui.element("toggleLog", containing: "Hide Log").press()
        _ = try ui.element("toggleLog", containing: "Show Log")
        try check(source, files)
        try peer?.verify()
        if !large {
            func resetTarget(_ expected: [String: String]) throws {
                // Rebuild only this run's local fixture after verifying every entry.
                try check(target, expected)
                try require(ui.main?.find("right.host")?.help == to, "Unexpected target")
                try ui.element("result.close").press()
                try FileManager.default.removeItem(at: target.appendingPathComponent("Add.txt"))
                for (name, value) in before {
                    try value.write(to: target.appendingPathComponent(name), atomically: true, encoding: .utf8)
                }
                try ui.element("right.arrow.clockwise").press()
                _ = try ui.element("right.item.Trash")
                try wait("refreshing fixture") { ui.main?.find("right.item.Add.txt") == nil }
                try check(target, before)
            }
            try ui.measure("Quick sync requires review of occupied items") {
                try resetTarget(files)
                try ui.element("review.deleteExtras").press()
                try ui.key(kVK_ANSI_A, commandShift)
                _ = try ui.element("left.selected", containing: "2 selected")
                try require(ui.main?.find("left.host")?.help == from && ui.main?.find("right.host")?.help == to,
                            "Refusing to quick sync unexpected folders")
                try ui.quickSync("Sync", title: "Sync 2 items")
                try ui.element("review.quiescent").press()
                try require(ui.main?.find("review.deletions") == nil, "Unexpected deletion approval")
                try ui.element("review.apply").press()
                _ = try ui.element("result.title", containing: "Sync completed", seconds: 60)
                _ = try ui.element("toggleLog", containing: "Show Log")
                try check(target, files.merging(before) { new, _ in new })
                try require(ui.main?.find("left.selected") == nil, "Quick sync left copied items checked")
                try resetTarget(files.merging(before) { new, _ in new })
                try check(source, files)
                try peer?.verify()
            }
            try ui.measure("Confirm Copy and restore confirmation in Settings") {
                try ui.key(kVK_ANSI_1, .maskCommand, focus: "left.files")
                try ui.key(kVK_Home)
                try ui.key(kVK_Space)
                try ui.element("sync.preview", containing: "Copy 1 item").press()
                try require(try ui.element("copy.from").help == from && ui.element("copy.to").help == to,
                            "Refusing to copy between unexpected endpoints")
                try ui.element("copy.dontAskAgain").press()
                try ui.element("copy.apply").press()
                _ = try ui.element("result.title", containing: "Copy completed", seconds: 60)
                _ = try ui.element("result.detail", containing: "1 item copied")
                try check(target, before.merging(["Add.txt": "added"]) { _, value in value })
                try ui.element("settings").press()
                let confirm = try ui.element("settings.confirmNewCopies")
                try require(confirm.attribute(kAXValueAttribute) as? Bool == false, "Copy opt-out wasn't saved")
                try confirm.press()
                try wait("turning confirmation back on") { confirm.attribute(kAXValueAttribute) as? Bool == true }
                // With SSH connected, AXFocusedUIElement can identify an
                // enclosing group. Check the actual button and exercise Space.
                func dismissSettings() throws {
                    try ui.key(kVK_Escape)
                    try wait("focus restored to Settings") {
                        ui.main?.find("settings.done") == nil &&
                        ui.main?.find("settings")?.attribute(kAXFocusedAttribute) as? Bool == true
                    }
                }
                try dismissSettings()
                try ui.key(kVK_Space)
                _ = try ui.element("settings.done")
                try dismissSettings()
            }
        }
    }
}

// HOME isolates the files, but cfprefsd can still share the installed
// app's settings and last-job locator. Give each test its own defaults domain.
func windowBundle(_ original: URL, in directory: URL, id: String) throws -> URL {
    func runTool(_ tool: String, _ arguments: [String]) throws {
        let task = Process()
        task.executableURL = URL(fileURLWithPath: "/usr/bin/" + tool)
        task.arguments = arguments
        try task.run()
        task.waitUntilExit()
        try require(task.terminationStatus == 0, "\(tool) failed preparing the test bundle")
    }
    let app = directory.appendingPathComponent("PairSync.app")
    let plist = app.appendingPathComponent("Contents/Info.plist")
    try runTool("codesign", ["--verify", "--deep", "--strict", original.path])
    try FileManager.default.copyItem(at: original, to: app)
    try require(plist.resolvingSymlinksInPath().path == plist.path, "Unexpected test bundle layout")
    try runTool("plutil", ["-replace", "CFBundleIdentifier", "-string", id, plist.path])
    try runTool("codesign", ["--force", "--sign", "-", "--identifier", id, app.path])
    try runTool("codesign", ["--verify", "--deep", "--strict", app.path])
    try require(Bundle(url: app)?.bundleIdentifier == id, "Expected an isolated test bundle")
    return app
}

@MainActor
func run() async throws {
    let args = CommandLine.arguments.dropFirst()
    let large = args.contains("--large")
    let streaming = args.contains("--stream")
    let paths = args.filter { $0 != "--large" && $0 != "--stream" }
    try require(paths.count <= 1 && !(large && streaming),
                "Usage: Scripts/test-window.swift [--large | --stream] [path/to/PairSync.app]")
    let url = URL(fileURLWithPath: paths.first ?? "dist/PairSync.app").standardizedFileURL
    let id = "com.pairsync.app"
    try require(Bundle(url: url)?.bundleIdentifier == id, "Build the app first with Scripts/build-app.sh")
    try require(AXIsProcessTrusted(), "This test needs Accessibility permission for the terminal running it.")
    let session = CGSessionCopyCurrentDictionary() as? [String: Any]
    try require(session?[kCGSessionOnConsoleKey] as? Bool == true &&
                session?["CGSSessionScreenIsLocked"] as? Bool != true,
                "This test needs an unlocked foreground desktop.")
    // This default applies only to AX calls made by this test process.
    try require(AXUIElementSetMessagingTimeout(AXUIElementCreateSystemWide(), 2) == .success,
                "Cannot set the window test's Accessibility timeout.")
    try require(NSRunningApplication.runningApplications(withBundleIdentifier: id).isEmpty,
                "Quit PairSync before running the window test.")
    let peer = ProcessInfo.processInfo.environment["PAIRSYNC_TEST_PEER"].map { Peer(name: $0) }
    try require(peer == nil || !(large || streaming), "Run the large local tests separately from the SSH test")
    let fixture = Fixture(large: large, streaming: streaming, peer: peer)
    let files = fixture.incoming
    let testID = "com.pairsync.window-test." + UUID().uuidString
    let directory = fixture.home.deletingLastPathComponent().appendingPathComponent(testID)
    try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: false,
                                            attributes: [.posixPermissions: 0o700])
    var launched: NSRunningApplication?
    var remotePath: String?
    defer {
        if let remotePath, !remotePath.isEmpty {
            do { try peer?.clean() } catch { print("Check the remote test folder \(remotePath)") }
        }
        func stopped() -> Bool {
            guard let launched else { return true }
            return launched.isTerminated || (kill(launched.processIdentifier, 0) != 0 && errno == ESRCH)
        }
        if let launched, !stopped() {
            let window = Window(process: launched, app: AXUIElementCreateApplication(launched.processIdentifier))
            // A modal sheet can defer Quit. Never leave a preview or a
            // download open on the desktop if a window assertion fails.
            for id in ["settings.done", "left.cancel", "right.cancel", "quicklook.close", "folder.cancel", "copy.cancel", "review.cancel", "cancelTransfer"] {
                if let cancel = window.main?.find(id) {
                    try? cancel.press()
                    try? wait("dismissing \(id)", seconds: 3) { window.main?.find(id) == nil }
                }
            }
            launched.terminate()
            try? wait("test app to quit", seconds: 5, until: stopped)
        }
        if stopped() {
            UserDefaults.standard.removePersistentDomain(forName: testID)
            try? FileManager.default.removeItem(at: directory)
            try? FileManager.default.removeItem(at: fixture.home)
        } else { print("Fixture retained at \(fixture.home.path)") }
    }
    let isolated = try windowBundle(url.resolvingSymlinksInPath(), in: directory, id: testID)
    try fixture.prepare(files)
    remotePath = try peer?.create()
    let config = NSWorkspace.OpenConfiguration()
    config.createsNewApplicationInstance = true
    var environment = ["HOME": fixture.home.path, "CFFIXED_USER_HOME": fixture.home.path]
    environment["LLVM_PROFILE_FILE"] = ProcessInfo.processInfo.environment["LLVM_PROFILE_FILE"]
    config.environment = environment
    let process = try await NSWorkspace.shared.openApplication(at: isolated, configuration: config)
    try require(process.bundleIdentifier == testID && process.bundleURL?.resolvingSymlinksInPath().path == isolated.path,
                "Refusing to send events to another app")
    launched = process
    print("Testing PairSync pid \(process.processIdentifier)")
    let ui = Window(process: process, app: AXUIElementCreateApplication(process.processIdentifier))
    try fixture.exercise(ui, files: files, peerPath: remotePath)
    print(streaming ? "PASS • Streaming Copy and receiver receipt verified" :
          "PASS • Cancellation, Whisk sync, and receiver receipt verified")
}

do {
    try await run()
} catch {
    FileHandle.standardError.write(Data("Window test failed • \(error)\n".utf8))
    exit(1)
}
