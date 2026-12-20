import Foundation
import SQLite3

/// Disk-backed spelling guard for large comparisons. Temporary SQLite databases
/// are private, paged, and disappear at close. No user database is opened.
final class SpellingIndex {
    private var db: OpaquePointer?
    private var insert: OpaquePointer?
    private var lookup: OpaquePointer?
    private let failure = UserError("Couldn’t check destination spellings. Check available temporary disk space.")

    init() throws {
        guard sqlite3_open("", &db) == SQLITE_OK,
              sqlite3_exec(db, """
                PRAGMA cache_size=-8192;
                CREATE TABLE names (key BLOB PRIMARY KEY, original BLOB NOT NULL) WITHOUT ROWID;
                BEGIN;
                """, nil, nil, nil) == SQLITE_OK,
              sqlite3_prepare_v2(db, "INSERT OR IGNORE INTO names VALUES (?,?)", -1, &insert, nil) == SQLITE_OK,
              sqlite3_prepare_v2(db, "SELECT original FROM names WHERE key=?", -1, &lookup, nil) == SQLITE_OK
        else { throw failure }
    }

    deinit {
        sqlite3_finalize(insert)
        sqlite3_finalize(lookup)
        sqlite3_close(db)
    }

    func add(key: String, name: String) throws -> String? {
        let copy = unsafeBitCast(-1, to: sqlite3_destructor_type.self)
        let canonical = key.precomposedStringWithCanonicalMapping
        defer { sqlite3_reset(insert); sqlite3_reset(lookup) }
        guard sqlite3_bind_blob(insert, 1, canonical, Int32(canonical.utf8.count), copy) == SQLITE_OK,
              sqlite3_bind_blob(insert, 2, name, Int32(name.utf8.count), copy) == SQLITE_OK,
              sqlite3_step(insert) == SQLITE_DONE else { throw failure }
        if sqlite3_changes(db) == 1 { return nil }
        guard sqlite3_bind_blob(lookup, 1, canonical, Int32(canonical.utf8.count), copy) == SQLITE_OK,
              sqlite3_step(lookup) == SQLITE_ROW, let bytes = sqlite3_column_blob(lookup, 0) else { throw failure }
        return String(decoding: UnsafeRawBufferPointer(start: bytes, count: Int(sqlite3_column_bytes(lookup, 0))), as: UTF8.self)
    }
}
