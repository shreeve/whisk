# How Whisk works

The `whisk` command and the Mac app are two front ends for one Rust library. Each builds a request, shows the review that comes back, and applies it. All the rules about files live in the library.

```text
 the whisk command          the Mac app
 src/bin/whisk/             macos/Sources/
        │                        │
        │                  include/whisk.h
        │                  src/ffi.rs
        └────────┬───────────────┘
          src/transfer.rs            the two folders, wherever they are
                 │
          src/sync/                  compare, review, copy, sync
                 │
          src/ssh/                   login, helper, Thunderbolt cable
```

## Three rules

Everything else can change. These hold for every copy and sync, and the tests check them.

1. **A name always holds a complete file,** old or new. Each file is written under a private name beside its final one, then renamed.
2. **Nothing is replaced or deleted unless it is still what the review showed.** Whisk looks at the item again just before it acts. A file that changed at the destination stays, and is listed. An extra item is deleted only while the source still lacks it.
3. **Whatever is left out is listed,** with the reason. Whisk never reports a clean result for an incomplete copy.

A pass does not stop for a file that changes or disappears. It copies the file as it is now, or moves on. There is no journal and nothing to recover: after an interruption, the next sync finds what is missing.

## Copy

A copy needs no review, because it only uses names that are free. [`copy.rs`](../src/sync/copy.rs) counts the items, then copies with several threads. On one APFS volume it clones whole folders wherever a clone keeps every detail, and otherwise single files.

## Sync

**Compare.** [`plan.rs`](../src/sync/plan.rs) walks both folders in name order and decides on one action for each item: add, replace, change only details, delete, keep, skip, or conflict. [`ahead.rs`](../src/sync/ahead.rs) lists the next folders on other threads, so the walk rarely waits. A conflict is something Whisk will not decide, such as a file where the source has a folder.

A comparison works through these steps and stops at the first answer:

1. Different sizes: changed.
2. Same size and date, in Quick Mode: the same. Dates are compared as finely as both disks can store them.
3. At least 1 MB (1,048,576 bytes): compare the first 16 KB (16,384 bytes). If they differ, changed.
4. Read the whole file once.

In Quick Mode, tags and permissions are trusted too if the copy is newer than the last change of any kind to its original. Between computers this allows for the difference between their clocks. A tag changed only on the copy can go unnoticed. Turn Quick Mode off, or use `--checksum`, to find it.

**Review.** [`store.rs`](../src/sync/store.rs) keeps the result. Long reviews go to a private temporary file, so memory stays small for millions of items. [`approve.rs`](../src/sync/approve.rs) turns a review into permission to act, only if the person agreed to the exact number of deletions and conflicts. It works once.

**Apply.** [`direct.rs`](../src/sync/direct.rs) makes the changes in one pass: new and changed files on several threads, then links, deletions from the inside out, and folder dates last. At the end Whisk checks that both folders are still in place, so an unplugged drive is an error and not a list of missing files. Then it asks the disk to store everything.

[`files.rs`](../src/sync/files.rs) and [`metadata.rs`](../src/sync/metadata.rs) carry over the details: dates, permissions, hard links, empty ranges, tags, access rules, and flags.

**Verify** is off by default. With it, each new file is read back and compared before it gets its name.

## Another computer

Whisk runs at both ends of one SSH connection. The end with the destination compares, keeps the review, and writes. The end with the source only answers questions about the folder it offered, and refuses paths outside the request.

**Login.** Whisk starts the system’s `ssh`, which handles keys, prompts, and host names. The only thing the other shell sees is [one fixed script](../src/ssh/bootstrap.sh). It starts the matching helper from `~/.local/lib/whisk/<version>`, or receives it first. Paths and everything else travel inside the connection. Both ends must have the same protocol number.

**Compare.** The source [sends its listings](../src/sync/remote/listing.rs) in large groups. The destination compares them with its own and asks for checksums (XXH3, 128 bits) only where the listings cannot decide.

**Copy.** The destination [asks for many items ahead](../src/sync/remote/pass.rs) without waiting, and the source answers in order. This is why thousands of small files do not take thousands of round trips.

**Thunderbolt.** If both Macs have a Thunderbolt bridge on one network, the file data takes [a connection of its own](../src/ssh/direct.rs). It is encrypted with TLS 1.3, tied to the cable at both ends, and vouched for over SSH, so no other computer can take its place. A custom port, proxy, or jump host in the SSH settings turns this off. If the connection cannot open, usually because macOS denies local network access, the command logs in again with SSH over the cable, and the app keeps the login it has. The choice is made before any file is sent.

## Source map

| | |
| --- | --- |
| `src/transfer.rs` | What a front end calls: `Session`, `compare`, `copy`, `Review` |
| `src/sync/mod.rs` | Requests, actions, reasons, and reviews |
| `src/sync/place.rs` | What a typed path means, on either computer |
| `src/sync/scan.rs` | Listing folders without following links |
| `src/sync/{plan,ahead,compare}.rs` | Deciding what is different |
| `src/sync/{copy,direct,files,metadata}.rs` | Writing |
| `src/sync/remote/` | The same work with the source on another computer |
| `src/ssh/` | Login, helper, and cable |
| `src/ffi.rs`, `include/whisk.h` | The app’s way in |
| `src/bin/whisk/` | The command: options, screen output |
| `src/bin/whisk-engine.rs` | The helper that the app sends to another Mac |
| `macos/Sources/WhiskJob.swift` | The app’s side of the bridge |
| `macos/Sources/Workspace.swift` | What the window is doing |
| `tests/engine/`, `tests/command.rs`, `macos/Tests/` | Tests |

In the app, `WhiskApp`, `whisk`, and `whisk-engine` are three programs from one build. The packaging script checks that they agree on the protocol and the header.

## Limits

- Whisk copies each file at its own moment. For one consistent moment across a whole folder, close the programs that write to it first.
- A sync replaces a changed file whole. [Sending only the changed parts](ideas.md) is an idea for slow links.
- One side of a transfer must be on this computer.
- If Whisk is killed outright, up to one file per thread can stay behind with a name that starts with `.whisk-`. It is safe to delete.
