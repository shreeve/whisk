# How Whisk moves data

`whisk SOURCE... DESTINATION` copies one or more files and directories locally or over SSH. All sources must be local or share one SSH host. Only one side can be remote. SSH controls remote transfers. Whisk prefers an available, verified Thunderbolt Bridge for direct TLS and can also carry data over SSH.

## Reviewed folder jobs

The [headless library](../src/sync/mod.rs), [CLI](../src/review.rs), and [Mac app](../macos/Sources/WhiskUpdater/FolderJob.swift) share one local folder workflow. Copy creates absent targets. Folder jobs operate on the contents of two existing, separate directories with stable local names. They treat each root as a container.

1. **Compare.** Scan both sides concurrently. On macOS use `getattrlistbulk` with descriptor-relative lookup for missing attributes, reject flagged placeholders and firmlinks, and reject ambiguous names. On Linux use descriptor-relative traversal with `openat2` mount checks. Omit excluded descendants on both sides and protect their enclosing destination directories. Retain special-file skips. Incomplete scans fail.
2. **Review.** Join byte-preserving relative paths, compare regular files by size and precise mtime, and check literal link text and supported metadata. `--checksum` and Verify use two readers per side to hash entire files with XXH3-128. Each reviewed plan ID is a 32-digit hexadecimal XXH3-128 fingerprint of the roots, mode, exclusions, checksum choice, observed versions, and ordered actions. It detects staleness in trusted folders. It is neither a secret nor a credential.
3. **Apply.** Recreate the requested plan and require the reviewed ID. Take shared source and exclusive destination advisory locks and revalidate the inventories. Up to four workers stage whole files, links, and directories in separate slots inside `.whisk-transaction` on the destination. Same-device macOS copies try `fclonefileat`. Streamed files use one 1 MiB buffer per worker. Check the private inventory independently, reread staged data when requested, and revalidate both trees before publication.
4. **Publish.** Record intent in the journal. Install additions exclusively, exchange updates into private slots, and check both identities. Apply approved file metadata through open descriptors. Mirror moves reviewed extras into empty slots last, descendants first, after confirming absence under a pinned source parent. Finalize directory metadata bottom-up. Check the displaced inventory, record completion, and remove only known slots. Never recursively purge an unexpected tree.

**Stop other writers.** Advisory locks coordinate cooperating jobs on the same roots. Rename exchange cannot condition the operation on the identity of the old occupant. Each rename is atomic individually; a whole job can finish partially. The journal supports [manual reconciliation](verification.md#interrupted-publication). No whole-tree atomicity, power-loss durability, or Undo is promised. The current manifests and Mac review rows reside in memory.

Folder JSON uses one object per line. UTF-8 names are required for JSON paths. Preview emits `change` records (`path`, `action`, and logical regular-file `bytes`) followed by `plan` (`id`, `changes`, `bytes`, `skipped`, `blocked`, `checksum`, `algorithm`, and `elapsed_ms`). `algorithm` is `XXH3-128` or null. `changes` counts only `add`, `update`, `metadata`, and `delete`. `extra`, `conflict`, and `skip` are informational or blocking. Verify exits nonzero on any row. A preview never authorizes itself.

Apply emits `progress` (`phase: staging`, `files` counting prepared operations, `bytes`, `path`, and `elapsed_ms`), then `complete` (`entries`, `bytes`, `skipped`, and `elapsed_ms`) on success. A failure emits `error` with `message` and exits nonzero. Require the expected terminal event and a zero exit. The app drains both pipes, checks the policy and row totals, invalidates stale reviews, and requires separate confirmation for Mirror.

## Local pipeline

```text
source tree → sorted walker → 8 readers → ordered tar/PAX encoder
                                                    │
                                              16 MiB ring
                                                    │
new target ← no-replace rename ← staged copy ← Rust receiver
```

1. [Parse the operands](../src/plan.rs). Keep the raw destination slash. Check the source type, resolve the destination parent, reject conflicts, and compare filesystem identities along the parent chain to prevent copying a tree into itself.
2. [Prepare a private staging directory](../src/lib.rs) beside the final target. The walker aborts if it encounters this staging name inside the source. The source name determines the external layout. The stream uses a fixed `root` member for a single source and a synthetic `root` directory for a batch. All hard-link references stay within this tree.
3. [Read in parallel](../src/sender.rs) in batches of 32. Encode fractional modification times with PAX. Eight workers each have eight 1 MiB payload blocks. A single coordinator emits the ordered stream into a [recycling pipe](../src/ring.rs) with sixteen 1 MiB blocks. The sender flushes the last partial block explicitly. Payload capacity is bounded. Directory lists, metadata, and link maps use additional memory.
4. [Decode in order](../src/receiver.rs) with the Rust `tar` crate. Dispatch independent small files to at most three background writers. The decoder is the fourth writer. It streams large files and handles overflow. Close the input on failure to unblock the sender.
5. Validate the archive terminator, join the writers, and compare completed file bytes with declared sizes. Resolve hard links after their files exist. Create symlinks last, preserving their target text. Member paths and hard-link sources must stay inside staging. Protocol 8 sends zero-payload records for pipes, sockets, and character and block devices. The receiver records each skip without creating the object. Both endpoints count these records during stream verification and omit them from the copied entry count.
6. Join the sender, require success at both ends, and compare entry and stream byte counts. Apply directory metadata from children to parents. Publish each target with an atomic no-replace rename. Any target created during the copy wins the race. Record elapsed time through publication and measure independent verification separately.

The `ptar` and `ring` Cargo examples exercise the same code. `ptar` accepts a user-selected archive root and `ring` relays raw bytes. The integrated copy never starts either program or writes an intermediate archive.

### Parallel writes

A copy of a single file runs directly on the decoder. Inside a directory, files up to 128 KiB go to lazily started workers in round-robin order. Each queue holds two jobs. If a queue is full, the decoder writes that file immediately. At four writers the three queues, their active jobs, and one decoder job hold at most 1.25 MiB of file data. Larger files stream through a reusable 1 MiB buffer.

Each writer creates its file exclusively and uses the open descriptor to set its modification time and permissions. Progress counts completed small files and streamed chunks. A worker error prevents publication, including a failure reported after the decoder reaches the end of the archive. See the [receiver measurements](benchmarks.md) for the worker and buffer comparisons.

### File selection

The source walker includes dotfiles. Each `--exclude NAME` prunes an exact file or directory basename at any depth below the selected root. The controller sends the exclusions to the remote sender on a pull. Its selection step runs before batch assignment, file reads, and hard-link tracking. Future extension rules and per-directory `.whiskignore` files should decide separately whether to include an entry and whether to descend into a directory. A file extension allowlist must still reach matching descendants. Whisk does not read `.gitignore`.

## Three roles, one command

Each transfer has three roles. They can share a machine or run on three different machines.

| Role | Responsibility |
| --- | --- |
| Controller | Runs where the user invokes Whisk. Plans the copy, starts both endpoints, selects a route, and reports progress and the final result. |
| Source | Resolves the source path, walks the tree, reads files, and sends the stream. |
| Destination | Resolves the target, checks for conflicts, receives the stream, and publishes the completed copy. |

The CLI rejects a remote-to-remote request before connecting to either host. The planned remote-to-remote command runs on **B** and copies a directory from **A** to **C**.

```sh
whisk A:photos C:incoming/
```

```text
                    B (controller)
                   /              \
              SSH /                \ SSH
                 /                  \
         A (source) ─── file data ───▶ C (destination)
```

B uses its own SSH access to A and C to start both ends and coordinate the transfer. A sends the contents of `~/photos` directly to C, which creates `~/incoming/photos`. B receives progress and completion messages. No file contents pass through B, and neither endpoint needs an SSH login to the other.

## Operand semantics

Parse the operands independently. Each names a path and an optional SSH host, including an optional user. Preserve the destination's trailing slash before normalizing paths. For a single source, a trailing slash appends the source basename. Without it, the destination names the target itself.

For multiple sources, the final operand names a directory. A trailing slash requires it to exist. Without the slash, a missing directory becomes the new target. The controller validates distinct basenames and a common source host. The sender walks only the named roots in byte order under a synthetic archive directory. One encoder, hard-link map, transport, and receiver serve the batch.

On push the controller sends the basenames for conflict checks. On pull it sends the source paths so the remote sender can open them. The receiver checks the top-level archive members against the request and excludes the synthetic directory from the reported entry count. In an existing directory, Whisk checks all names before receiving data and again before publication. It publishes one item at a time without replacement. An interruption or a late race during those renames can leave a subset published. A new directory is published as a unit.

The `--files-from0` interface takes a single directory and a NUL-terminated selection of its immediate children. PairSync uses this form to avoid argument length limits and stage a complete selection in one transfer.

| Command run on B | Source | Result |
| --- | --- | --- |
| `whisk ./photos ./incoming/` | B | B creates `./incoming/photos`. |
| `whisk ./photos studio:incoming/` | B | `studio` creates `~/incoming/photos`. |
| `whisk ./photos studio:incoming` | B | `studio` creates `~/incoming` with the contents of `photos`. |
| `whisk A:photos ./incoming/` | A | B creates `./incoming/photos`. |
| `whisk A:photos A:docs/notes ./incoming/` | A | B creates `./incoming/photos` and `./incoming/notes`. |
| `whisk A:photos C:/archive/` | A | Remote-to-remote transfers are planned. |

### PairSync staging receipts

PairSync uses the private `--stage-receipt` option with JSON, a pinned SSH master, a fresh directory and an exact selection. Both peers still speak `WHISK-8`. The pinned client and installer also check the `--whisk-stage-protocol` identifier. The staging peer lives at `~/.local/lib/pairsync/<version>/stage-v4/whisk`. Option bit 8 signals a live selection in either direction. On push the receiver appends the 64 ASCII hex characters of its metadata seal to DONE. On pull the local receiver produces the same seal. Only this mode adds `stage_seal` to the completion event.

The sender can omit a descendant that disappears before its header starts. It subtracts those names from the stream counts. Explicitly selected names remain mandatory. Other read errors and changes during a file read fail the stream. A live copy reflects observations at different times. Run another sync to reconcile later edits.

The receiver keeps a 32-byte SHA-256 metadata digest per delivered entry in archive order. Each record binds the raw relative path, type, size, device, inode, modification and change times, link count, permissions and ownership. Whisk records files through open descriptors after writing and updates link groups after creating aliases. It applies folder timestamps and permissions deepest first, processing independent directories at each depth in parallel. It refreshes the enclosing root after its rename.

The receiver writes a private, exclusively created `<batch>.folders` file alongside the staged selection. It contains the 64 ASCII hex characters of the ordered metadata digest followed by raw relative directory paths in archive order, each terminated by NUL. The synthetic root is implicit. The completion seal is SHA-256 over this file. Only the 64-character seal crosses the control channel. The index is limited to 512 MiB and belongs to the same cleanup journal as the batch. It never moves into the destination.

PairSync calls `--whisk-check-folders` with the expected seal, NUL and batch path on stdin. The helper checks the private index before using its names. It opens directories beneath a pinned root without following links. Up to eight readers fetch metadata across different depths with at most two outstanding jobs per worker. On macOS, `getattrlistbulk` supplies complete regular-file records. Links and incomplete attributes need separate non-following reads. Unsupported or very wide listings (over 16,384 entries) use a sorted name list and descriptor-relative metadata reads.

A single consumer matches every live directory to its scheduled name in raw byte order. It reproduces the original tree digest and PairSync's existing Undo digest, checks hard-link containment and returns counts, unique bytes and logical bytes. An extra, missing or changed record prevents publication. This is still a fresh metadata check of every entry, with no content reread. It cannot freeze a live filesystem. PairSync verifies the selected names, authorizes exclusive moves and records the moved roots separately.

Each endpoint resolves its own paths. Local relative paths start in the invoking directory. Remote relative paths start in the remote account's home, and absolute paths stay absolute. Let the controller's SSH client resolve aliases, usernames, and connection settings. An alias known to B may mean nothing to A or C.

## SSH authentication and setup

**If you can run commands with `ssh studio`, use the same name with Whisk.** The remote account needs permission to install and run a compatible helper and to access the requested paths. An SFTP-only account cannot start it.

The [SSH controller](../src/ssh/mod.rs) invokes the system OpenSSH client. Use `~/.ssh/config` for usernames, ports, identity and certificate files, jump hosts, ciphers and compression. OpenSSH checks host keys and handles keys, the agent, passwords, passphrases and interactive challenges. Whisk has no password, key or certificate options and never reads or stores credentials. Interactive prompts stay on the terminal. When standard input is not a terminal, Whisk asks OpenSSH for `BatchMode=yes` so unattended copies fail if interaction is required.

1. Start one authenticated connection. Reserve stdin and stdout for the protocol. Disable PTY allocation, forwarding of the agent, X11 and configured ports, and unrelated login commands. Keep diagnostics on stderr.
2. Run a [fixed shell command](../src/ssh/bootstrap.sh) in the account's home directory. Reuse a compatible `~/.local/bin/whisk` by protocol version. PairSync uses a private, versioned peer in `~/.local/lib/pairsync/<version>/whisk` over its pinned SSH connection. Symlinks stay under their package manager’s control. A missing or incompatible Whisk triggers a platform query. Use the controller executable for matching macOS or Linux systems and CPUs. For another supported target, look beside it for `whisk-<os>-<arch>` with OS `linux` or `macos` and architecture `aarch64` or `x86_64`. The build must run with the remote system libraries. If unavailable, explain which build is needed. Whisk never downloads an executable from the network.
3. Send exactly the binary length over SSH into a private temporary file in the install directory. Check its length and run its protocol probe before renaming it into place. Keep an existing helper on installation failure and refuse to replace symlinks or unrelated commands. Leave a successful installation available for future transfers.
4. Start that same executable by absolute path. Use length-prefixed path bytes on the control stream. Shell expansions, including a literal tilde in a remote path, are never performed. The source sends its basename and the receiver shares the staging name so traversal can stop if it encounters its own output.

### SSH data path

Whisk borrows Transfer's OpenSSH connection sharing and large-file striping. Transfer issues concurrent SFTP operations at file offsets. Whisk can spread **one** tar/PAX stream across channels while retaining its existing ordered decoder. Multiple channel windows can keep more data in flight on a high-latency path. They still share a TCP connection and SSH encryption.

- Start with one channel. For a directory or a file of at least 8 MiB, try four when the first request and preparation reply take at least 8 ms. This timing includes filesystem work and scheduling. It is a heuristic and avoids a separate network probe or tree scan.
- For comparisons set `WHISK_SSH_CHANNELS` to `auto` or a count from 1 through 8. In verbose mode Whisk reports the actual width. See [SSH measurements](benchmarks.md#ssh-performance).
- When multiple channels are possible, the first SSH process is the master for this transfer. [Additional sessions](../src/ssh/channels.rs) join its private control socket without prompting or making independent connections. On the far end, short-lived instances of the helper connect to a private Unix socket. Both socket directories have mode 0700. No additional network port is opened. If setup fails, fall back to one channel before sending file data.
- The [wire format](../src/ssh/wire.rs) assigns successive frames of up to 256 KiB to channels in rotation. The decoder reads in the same order. A zero-length frame ends each channel. A truncated frame, missing end marker or count mismatch aborts the transfer. After payload begins there is no silent retry or channel change.
- OpenSSH handles optional transport compression according to the host's configuration. Whisk adds no compression of its own. Keep the default simple and measure before enabling compression for a particular link.

### Direct TLS data path

The [direct transport](../src/ssh/direct.rs) uses SSH for startup, authentication, source and destination instructions, count verification, commit and acknowledgment. Only the ordered archive crosses a separate TCP connection. The SSH bootstrap requires `WHISK-8` for both data paths. This protocol supports multiple sources, pinned file identities, bridge negotiation, pull exclusions, and special-file skip records. To use the larger receive queue on a push, the remote helper must include that change. A failed receiver sends its diagnostic on the SSH control stream before staging cleanup. If the data socket closes first, the sender waits up to two seconds for this explanation.

1. In `auto` mode, directories and regular files of at least 8 MiB qualify on verified Thunderbolt routes or IPv4 link-local SSH connections. An explicit SSH channel count selects the SSH data path in auto mode. Set `WHISK_TRANSPORT=ssh` to keep all data on SSH. Set `WHISK_TRANSPORT=direct` to require TLS and allow private or loopback IPv4 addresses as well.
2. On macOS an eligible hostname or standalone private or link-local IPv4 address triggers [bridge discovery](../src/ssh/bridge.rs). Numeric requests require the same address in the SSH configuration and bridge offer. Pinned PairSync numeric transfers retain ordinary direct TLS. Respect SSH proxy, binding, address family, and nonstandard port configuration. Each Mac looks up the active Thunderbolt hardware port and checks the subnet and the route to the other bridge address scoped to that interface. This avoids selecting Wi-Fi when both interfaces have a link-local route. The client and listener bind to the checked interface index and address. The server checks the incoming peer IP. The authenticated SSH helper itself owns the ephemeral TLS key and validates the binding, so no second SSH login or host-key alias is needed. Without a bridge offer, the remote helper may bind one temporary listener on the server IP from `SSH_CONNECTION`. It sends the chosen port, address, and a fresh self-signed certificate over SSH. For that ordinary offer the client checks the target address against the supplied hostname or literal IP. SSH-only aliases that cannot be independently resolved can still use the SSH data path.
3. The client connects for both push and pull. Rustls uses TLS 1.3 with AES-128-GCM and the certificate supplied by SSH as its only trust anchor. The client sends its [TLS exporter channel binding](https://www.rfc-editor.org/rfc/rfc9266#section-2) through SSH. The server checks the same binding and acknowledges it over SSH before either side streams any data. An unexpected connection cannot authorize a transfer. The private key remains in memory.
4. The listener closes after setup. Connection and handshake attempts have bounded timeouts. Auto mode can fall back to SSH during setup. Once data begins, any interruption aborts the copy. A stalled data socket has a 120-second I/O timeout.
5. A network reader decrypts into a bounded queue while the receiver writes files. Verified Thunderbolt connections use 64 reusable 1 MiB blocks to absorb about 16 ms of disk stalls at 4 GB/s. Other direct connections use eight 256 KiB blocks. The receiver requires the tar terminator, authenticated TLS closure, and matching source counts over SSH. Publication follows the same rules for both paths.

The [hardware results](benchmarks.md#direct-tls-versus-ssh-over-thunderbolt) use the bridge address explicitly. The hostname trials verify discovery while SSH uses a separate network interface.

## Transfer events

The CLI handles validation, transport and publication for both the terminal and the SwiftUI app. The app launches the bundled binary with an argument array and reads both pipes concurrently. It never runs the displayed shell command.

With `--json`, stdout carries newline-delimited JSON. A failure can occur before the first route event. Warnings and OpenSSH diagnostics still go to stderr.

| Event | Meaning |
| --- | --- |
| `route` | `transport` is `local`, `ssh` with `channels`, `direct`, or `thunderbolt` with `local` and `peer` IPv4 addresses. TLS pulls report the local `receive_block_bytes` and `receive_queue_bytes`. |
| `progress` | Cumulative `bytes` and `elapsed_ms` from the start of the copy. The `kind` is `archive` on push and `file` on pull and local copies. After the first regular file, `files` counts file paths reached, including hard links, and `path` gives the most recent name relative to the copy root. Samples are spaced about 100 ms apart, plus a final sample. The sender reports in archive order. No preliminary scan is required. |
| `skipped` | Each skipped special file has a `kind` and `path`. These events appear immediately before completion. |
| `complete` | After successful completion, report `entries`, regular file `bytes`, `archive_bytes`, `target` and `elapsed_ms`. |
| `error` | A diagnostic in `message`, followed by a failing exit status. |

A skipped root uses the source path. Nested skipped names are relative to the copy root. The reported kinds are `named pipe`, `Unix socket`, `character device`, and `block device`. If every source operand is a special file, Whisk can succeed with zero entries and create no target. A real directory containing only skipped children still produces a directory.

Require both a complete event and exit status zero. A progress count is never proof of publication. In JSON mode SIGTERM requests cancellation. The engine checks for cancellation while copying and before committing. If a connection is lost after commit authorization, inspect the destination before retrying.

### PairSync integration

The protocol 8 PairSync build launches its bundled Whisk executable. PairSync owns the preview, destination policy, checksums, and Undo. It can stage a selection with `--files-from0` in one invocation. For an eligible new large file it can invoke Whisk for a single private staging path on the destination volume. The integration supplies the verified SSH control socket and bridge address, requires direct TLS and pins the source device, inode and length. It fails if the authenticated master is gone. PairSync checks the staged file, revalidates the preview and publishes exclusively. Only the staging step is eligible for fallback.

## Choose the data path separately

The **control plane** carries setup, route negotiation, progress, errors, cancellation, and completion. The **data plane** carries file contents between source and destination. They can share an SSH connection while remaining separate in the implementation.

- **Local copy.** Connect the sender and receiver with a bounded in-process stream.
- **Push or pull.** Keep SSH for control. Use either the direct TLS stream or one or more channels on the authenticated SSH connection.
- **Remote to remote (planned).** B exchanges reachable addresses and short-lived session credentials with A and C over their respective SSH sessions. Either endpoint may initiate the connection. Authenticate both peers and encrypt the stream before sending file contents. File data always flows from A to C.

SSH access from B to both hosts does not guarantee a network route between them. If neither endpoint can reach the other, report the failed route and stop. Never silently relay a remote-to-remote copy through B. Show the selected route to the user.

## Future comparison of multiple routes

**Select the fastest safe data path between the source and destination, independently of how the controller reached them.** If two laptops can communicate over Wi-Fi and a faster Thunderbolt cable connects them, Whisk should use Thunderbolt for the files. SSH can stay on Wi-Fi. The user should never have to look up an IP address, change the default route, or name an interface.

1. **Discover paths at both endpoints.** Exchange usable interface addresses and link capabilities over the control sessions. Consider Thunderbolt Bridge, wired Ethernet, Wi-Fi, and other reachable paths. In a three-machine transfer, compare A's paths to C. B's network speed is irrelevant to that choice.
2. **Check the actual route.** Try the most promising candidates first. Bind probes and the file transfer itself to the selected address or interface. Confirm the peer and outgoing interface on the connection carrying the files. A connected cable alone does not establish that traffic will cross it. For link-local addresses, use each endpoint's own interface scope.
3. **Compare transfer speed.** Use link information to prioritize candidates and short, bounded, authenticated probes in the transfer direction to resolve uncertainty. Compare effective throughput with encryption and transport overhead included. Keep setup inexpensive for small copies and avoid a full tree scan. Never select a slower path simply because it connected first.
4. **Report the selection.** Show the data interface and transport separately from the SSH control connection. If a preferred path fails during setup, try the next fastest eligible path and explain the fallback. If an active stream breaks, stop safely and renegotiate before retrying. Never publish a partial copy or silently route file data through a third machine.

Test with SSH over Wi-Fi and a faster Thunderbolt link between the endpoints. Confirm that payload bytes use the cable. Repeat with the cable unplugged, a connected but unreachable bridge, and a reachable bridge slower than another path. For the three-machine case, give only A and C a shared cable. B must still choose that link. Exercise these decisions with simulated routes first and validate real interface counters and time through receiver acknowledgment on hardware.

## Planned interfaces for remote-to-remote support

Preserve these boundaries when adding three-machine support.

- **Plan.** Represent the source and destination independently in one transfer plan. Keep the controller's location separate. The planner must handle two remote operands without trying to open either path on the controller.
- **Endpoint sessions.** Give local and SSH endpoints the same operations for preparation, startup, progress, cancellation, and completion. The controller coordinates sessions through these operations.
- **Route selection.** Keep discovery and ranking separate from opening the data stream. Rank each combination of network path and transport. A single transport can run over several interfaces. Adding another transport should leave the planner and copy engine unchanged.
- **Stream.** Give the sender a writer and the receiver a reader. Keep SSH setup, socket selection, and terminal output outside the copy engine. The controller must be able to coordinate two endpoints without owning either end of the payload stream.
- **Results.** Track source and destination results separately. A successful SSH exit or end of stream alone cannot establish that the copy succeeded.

Test all four placements in the planner from the start. Use simulated endpoints to verify that B can start, monitor, and cancel an A-to-C transfer without reading payload bytes. Until direct remote-to-remote transfer is implemented, reject that plan before changing either host. When implemented, test with B able to reach both hosts over SSH, no SSH credentials shared between A and C, and both reachable and blocked data routes.

## Remote completion and verification

The source reports entry and archive byte counts after all frames. The receiver validates the archive, checks those counts and joins its writers before publication.

- On a push the remote receiver reports the prepared counts. The controller checks them and the extra channel exits before sending commit authorization. The receiver applies final directory metadata and performs its no-replace rename. A lost final acknowledgment means an unknown outcome. Check the target before retrying.
- On a pull the controller owns the staged output. It waits for all SSH sessions to exit successfully before publishing. A successful SSH exit alone cannot authorize publication.
- On a normal failure, discard the staged copy. A hard kill or a machine crash may leave private staging files. Preserve the source until [independent verification](verification.md) succeeds.

## Parallel reads, ordered output

`ptar` walks directories depth first, sorting names by their bytes. The walker sends batches of 32 entries to workers in round-robin order. Each worker prepares ustar headers, adds pax records as needed, and reads file contents into eight reusable 1 MiB blocks. Workers read different files concurrently. A single large file flows through one worker.

The coordinator drains each batch in traversal order. It writes the first occurrence of a hard-linked file and points later entries back to it. This keeps links valid even when separate workers encounter the same inode. After all workers and the walker finish successfully, the coordinator writes one end marker.

Eight workers reserve 64 MiB for payloads, plus the output buffer, directory listings, queued paths, and hard-link map. A slow early batch can hold up later batches. Try a smaller `--batch` for uneven file sizes and compare the complete pipeline.

## Buffered writes

`ring` fills reusable blocks across short reads. A writer drains those blocks in order and returns them to the reader. The final block contains exactly the remaining bytes. Use `-b` for block size, `-m` for total buffer capacity, and `-p` for periodic statistics. The defaults are 1 MiB blocks and 128 MiB of buffering.

| Counter | What to investigate |
| --- | --- |
| Reader waited for space | All slots were occupied. Look at output speed. |
| Writer waited for data | The next block was unavailable. Look at traversal, reads, or compression. |
| Peak ready | The largest number of queued blocks. Compare it with the capacity before allocating more memory. |

Wait times include scheduling delays. A regular file accepts buffered writes by default. Use `--sync` to include a final `sync_all` on a regular output file and label that cost in any measurements.
