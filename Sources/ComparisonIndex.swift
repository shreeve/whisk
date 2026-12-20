import Foundation
import CryptoKit

/// A completed, clean comparison is a compact index of matched subtrees.
/// Never reuse a negative result, a partial scan, or a checksum comparison.
/// Checkpoints precede enumeration so edits during a scan invalidate it too.
struct ComparisonIndex: Sendable {
    struct Summary: Codable, Sendable {
        var entries = 0
        var files = 0
        var bytes: Int64 = 0
        var directories = [String]()
        mutating func note(_ row: FileChange) {
            entries += 1
            if row.isDirectory {
                // Only the upper levels need pruning rules. Bound their storage
                // even on excessively wide or deep projects.
                if directories.count < 4096, row.name != ".", row.name.utf8.filter({ $0 == 47 }).count < 3 {
                    directories.append(row.name)
                }
            } else if !row.isLink && !row.isSpecial {
                files += 1
                let sum = bytes.addingReportingOverflow(row.size)
                bytes = sum.overflow ? .max : sum.partialValue
            }
        }
    }

    struct Cursor: Codable, Sendable {
        let identity: String
        let event: UInt64
    }
    struct Record: Codable {
        let time: Date
        let source: Cursor
        let destination: Cursor
        let summary: Summary
    }

    let url: URL
    let source: Cursor
    let destination: Cursor
    let pruning: [String]

    static func prepare(_ plan: SyncPlan, store: RecoveryStore) async -> Self? {
        guard !plan.checksum, !plan.isUndo,
              (plan.source.host ?? plan.destination.host)?.supportsBatchMetadata != false else { return nil }
        var key = [store.root.path, plan.source.machine, plan.source.dir, plan.destination.machine,
                   plan.destination.dir, plan.mode.rawValue]
        switch plan.scope {
        case .selection(let roots): key += ["selection"] + roots.sorted()
        case .folder: key.append("folder")
        case .recovery: return nil
        }
        let id = SHA256.hash(data: key.nulDelimited).map { String(format: "%02x", $0) }.joined()
        let url = store.root.appending(path: ".comparison-" + id)
        let data = try? Data(contentsOf: url)
        let saved = data.flatMap { try? JSONDecoder().decode(Record.self, from: $0) }
        let age = saved.map { -$0.time.timeIntervalSinceNow } ?? .infinity
        let prior = age >= 0 && age < 3600 ? saved : nil
        do {
            async let left = read(plan.source, since: prior?.source.event)
            async let right = read(plan.destination, since: prior?.destination.event)
            let (a, b) = try await (left, right)
            var exclusions = [String]()
            if let prior, a.0.identity == prior.source.identity, b.0.identity == prior.destination.identity {
                exclusions = try unaffected(prior.summary.directories, dirty: a.1 + b.1)
            }
            return Self(url: url, source: a.0, destination: b.0, pruning: exclusions)
        } catch { return nil } // An unavailable event journal always means a full comparison.
    }

    func save(summary: Summary) {
        // Do not advance a checkpoint using a partially enumerated result.
        guard pruning.isEmpty, summary.entries >= 1024, !summary.directories.isEmpty else { return }
        let record = Record(time: Date(), source: source, destination: destination, summary: summary)
        do {
            _ = try RecoveryStore(root: url.deletingLastPathComponent()).openFolder()
            try JSONEncoder().encode(record).write(to: url, options: .atomic)
        } catch { /* Disposable optimization. A missing index costs a fresh scan. */ }
    }

    static func unaffected(_ directories: [String], dirty: [String]) throws -> [String] {
        guard dirty.count <= 4096, directories.count <= 4096 else { return [] }
        // A writer may have opened a path using a different case on APFS.
        // Conservatively rescan all case variants even on sensitive volumes.
        func folded(_ name: String) -> String {
            name.folding(options: .caseInsensitive, locale: Locale(identifier: "en_US_POSIX"))
        }
        var touched = Set<String>()
        let changed = Set(dirty.map(folded))
        for name in changed {
            guard name.isRelativeItemPath else { return [] }
            var path = ""
            for bytes in name.utf8.split(separator: 47) {
                let component = String(decoding: bytes, as: UTF8.self)
                path = path.isEmpty ? component : path + "/" + component
                touched.insert(path)
            }
        }
        var kept = [String]()
        var argumentBytes = 0
        for name in directories.sorted() {
            try Task.checkCancellation()
            let key = folded(name)
            guard name.isRelativeItemPath, !name.utf8.contains(where: { "*?[\\\n\r".utf8.contains($0) }),
                  !touched.contains(key) else { continue }
            let parent = (key as NSString).deletingLastPathComponent
            if changed.contains(key.firstComponent) || changed.contains(parent) { continue }
            if kept.contains(where: { name.hasPrefix($0 + "/") }) { continue }
            argumentBytes += name.utf8.count + 16
            if argumentBytes >= 64 * 1024 { break }
            kept.append(name)
            if kept.count == 128 { break }
        }
        return kept
    }

    private static func read(_ endpoint: SyncEndpoint, since: UInt64?) async throws -> (Cursor, [String]) {
        let output = try await endpoint.metadataCommand(events, fields: [String(since ?? 0)]).run().output()
        let rows = output.split(separator: "\0", omittingEmptySubsequences: false)
        guard rows.count >= 3, let id = UInt64(rows[1]), id > 0, rows.last == "end" else { throw RecoveryStore.invalid }
        return (Cursor(identity: String(rows[0]), event: id), rows.dropFirst(2).dropLast().map(String.init))
    }

    // Both endpoints use the system CoreServices API in a short-lived, read-only
    // helper. Replay with file events, watch-root, no-defer and full history.
    // Only accept a complete history on the same startup volume and boot.
    static let events = #"""
    require "fiddle/import"
    module Events
      extend Fiddle::Importer
      dlload "/System/Library/Frameworks/CoreServices.framework/CoreServices",
             "/System/Library/Frameworks/CoreFoundation.framework/CoreFoundation"
      extern "unsigned long long FSEventsGetCurrentEventId()"
      extern "void *CFStringCreateWithCString(void *, char *, unsigned int)"
      extern "void *CFArrayCreate(void *, void *, long, void *)"
      extern "void *CFRunLoopGetCurrent()"
      extern "int CFRunLoopRunInMode(void *, double, char)"
      extern "void *FSEventStreamCreate(void *, void *, void *, void *, unsigned long long, double, unsigned int)"
      extern "void FSEventStreamScheduleWithRunLoop(void *, void *, void *)"
      extern "char FSEventStreamStart(void *)"
      extern "void FSEventStreamFlushSync(void *)"
      extern "void FSEventStreamStop(void *)"
      extern "void FSEventStreamInvalidate(void *)"
      extern "void FSEventStreamRelease(void *)"
    end
    root = File.realpath(".").b
    id = Events.FSEventsGetCurrentEventId()
    s = File.stat(".")
    abort unless s.dev == File.stat("/private/tmp").dev && root != "/"
    boot = IO.popen(["/usr/sbin/sysctl", "-n", "kern.bootsessionuuid"], &:read).strip
    abort if boot.empty?
    STDOUT.binmode.write([boot, s.dev, s.ino, root].join(":"), "\0", id.to_s, "\0")
    since = Integer(STDIN.binmode.read.delete_suffix("\0"))
    if since == 0
      print "end"
      exit
    end
    abort if since > id
    done = false
    events = {}
    invalid = false
    ptr = Fiddle::TYPE_VOIDP
    cb = Fiddle::Closure::BlockCaller.new(Fiddle::TYPE_VOID, [ptr, ptr, Fiddle::TYPE_SIZE_T, ptr, ptr, ptr]) do |_, _, n, paths, flags, ids|
      n.times do |i|
        flag = flags[i*4,4].unpack1("L")
        if flag & 0xef != 0
          invalid = true
        elsif flag & 16 != 0
          done = true
        else
          path = Fiddle::Pointer.new(paths[i*8,8].unpack1("J")).to_s
          next if ids[i*8,8].unpack1("Q") <= since
          if !path.start_with?(root + "/") || events.size > 4096 || flag & 0x00300000 != 0
            invalid = true
          else
            events[path.byteslice(root.bytesize+1..-1)] = true
          end
        end
      end
    end
    mode = Events.CFStringCreateWithCString(nil, "PairSync", 0x08000100)
    item = Events.CFStringCreateWithCString(nil, root, 0x08000100)
    paths = Events.CFArrayCreate(nil, [item.to_i].pack("J"), 1, nil)
    stream = Events.FSEventStreamCreate(nil, cb, nil, paths, since, 0.01, 0x96)
    abort if stream.null?
    Events.FSEventStreamScheduleWithRunLoop(stream, Events.CFRunLoopGetCurrent(), mode)
    abort if Events.FSEventStreamStart(stream) == 0
    100.times do
      Events.CFRunLoopRunInMode(mode, 0.01, 1)
      break if done
    end
    Events.FSEventStreamFlushSync(stream)
    Events.FSEventStreamStop(stream)
    Events.FSEventStreamInvalidate(stream)
    Events.FSEventStreamRelease(stream)
    abort unless done && !invalid
    events.each_key { |name| STDOUT.write(name, "\0") }
    print "end"
    """#
}
