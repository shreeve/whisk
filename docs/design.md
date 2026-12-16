# How Whisk moves data

`whisk SOURCE DESTINATION` copies local files and directories. The planner recognizes local, push, pull, and remote-to-remote requests. The local controller rejects other placements before opening either path. The SSH and network sections describe planned behavior.

## Local pipeline

```text
source tree → sorted walker → 8 readers → ordered tar/PAX encoder
                                                    │
                                              16 MiB ring
                                                    │
new target ← no-replace rename ← staged copy ← Rust receiver
```

1. [Parse both operands](../src/plan.rs). Keep the raw destination slash. Check the source type, resolve the destination parent, reject conflicts, and compare filesystem identities along the parent chain to prevent copying a tree into itself.
2. [Prepare a private staging directory](../src/lib.rs) beside the final target. The walker aborts if it encounters this staging name inside the source. The source name determines the external layout. The stream uses a fixed `root` member for both files and directories, including all hard-link references.
3. [Read in parallel](../src/sender.rs) in batches of 32. Encode fractional modification times with PAX. Eight workers each have eight 1 MiB payload blocks. A single coordinator emits the ordered stream into a [recycling pipe](../src/ring.rs) with sixteen 1 MiB blocks. The sender flushes the last partial block explicitly. Payload capacity is bounded. Directory lists, metadata, and link maps use additional memory.
4. [Decode sequentially](../src/receiver.rs) with the Rust `tar` crate. Create files exclusively, stream large bodies through a reusable buffer, and resolve hard links against earlier files. Defer symlinks until all data paths have been written. Validate the archive terminator and close the input on failure so blocked workers can exit.
5. Join the sender, require success at both ends, and compare entry and stream byte counts. Apply directory metadata from children to parents. Publish with an atomic no-replace rename. Any target created during the copy wins the race. Record elapsed time through publication and measure independent verification separately.

The standalone drivers exercise the same code. `ptar` accepts a user-selected archive root and `ring` relays raw bytes. The integrated copy never starts either program or writes an intermediate archive.

### File selection

The source walker includes every supported entry, including dotfiles. Its selection step runs before batch assignment, file reads, and hard-link tracking. Future extension rules and per-directory `.whiskignore` files should decide separately whether to include an entry and whether to descend into a directory. A file extension allowlist must still reach matching descendants. Whisk does not read `.gitignore`.

## Three roles, one command

Each transfer has three roles. They can share a machine or run on three different machines.

| Role | Responsibility |
| --- | --- |
| Controller | Runs where the user invokes Whisk. Plans the copy, starts both endpoints, selects a route, and reports progress and the final result. |
| Source | Resolves the source path, walks the tree, reads files, and sends the stream. |
| Destination | Resolves the target, checks for conflicts, receives the stream, and publishes the completed copy. |

The planned remote-to-remote command runs on **B** and copies a directory from **A** to **C**.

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

Parse both operands independently. Each names a path and an optional SSH host, including an optional user. Preserve the destination's trailing slash before normalizing paths. A trailing slash appends the source basename. Without it, the destination names the target itself.

| Command run on B | Source | Result |
| --- | --- | --- |
| `whisk ./photos ./incoming/` | B | B creates `./incoming/photos`. |
| `whisk ./photos studio:incoming/` | B | `studio` creates `~/incoming/photos`. |
| `whisk ./photos studio:incoming` | B | `studio` creates `~/incoming` with the contents of `photos`. |
| `whisk A:photos ./incoming/` | A | B creates `./incoming/photos`. |
| `whisk A:photos C:/archive/` | A | C creates `/archive/photos`. |

Each endpoint resolves its own paths. Local relative paths start in the invoking directory. Remote relative paths start in the remote account's home, and absolute paths stay absolute. Let the controller's SSH client resolve aliases, usernames, and connection settings. An alias known to B may mean nothing to A or C.

## Planned SSH control

A working SSH account with ordinary command execution and permission to write and run the helper is sufficient on a supported platform. Setup requires no manual installation, package manager, privileged service, persistent daemon, or separately started receiver.

For each remote endpoint, the controller uses the same procedure regardless of which way the files will move.

1. Connect with the system SSH client and its normal host-key checks. Discover the remote operating system, CPU architecture, and available Whisk version.
2. Reuse a compatible `~/.local/bin/whisk`. Otherwise, create `~/.local/bin/`, transfer a matching binary over SSH to a temporary file, verify it, and install it atomically. Preserve a working installation if setup fails.
3. Launch the same executable in an internal source or destination mode by its full path. This works even when the remote shell omits `~/.local/bin` from `PATH`.
4. Exchange capabilities and transfer instructions over the SSH session. Send user paths as structured data and keep them out of shell commands.
5. Monitor progress, collect diagnostics, propagate cancellation, and clean up processes and temporary files belonging to this transfer. Leave the installed binary available for reuse.

All operations run with the account's permissions. Report which host and operation failed if an account cannot install the binary, launch it, read the source, or write the destination.

## Choose the data path separately

The **control plane** carries setup, route negotiation, progress, errors, cancellation, and completion. The **data plane** carries file contents between source and destination. They can share an SSH connection while remaining separate in the implementation.

- **Local copy.** Connect the sender and receiver with a bounded in-process stream.
- **Push or pull.** Use one encrypted SSH stream as the baseline. When a faster authenticated, encrypted direct connection is available, keep SSH for control and send data over that connection. SSH remains a candidate when direct paths are unavailable.
- **Remote to remote.** B exchanges reachable addresses and short-lived session credentials with A and C over their respective SSH sessions. Either endpoint may initiate the connection. Authenticate both peers and encrypt the stream before sending file contents. File data always flows from A to C.

SSH access from B to both hosts does not guarantee a network route between them. If neither endpoint can reach the other, report the failed route and stop. Never silently relay a remote-to-remote copy through B. Show the selected route to the user.

## Choose the fastest usable route automatically

**Select the fastest safe data path between the source and destination, independently of how the controller reached them.** If two laptops can communicate over Wi-Fi and a faster Thunderbolt cable connects them, Whisk should use Thunderbolt for the files. SSH can stay on Wi-Fi. The user should never have to look up an IP address, change the default route, or name an interface.

1. **Discover paths at both endpoints.** Exchange usable interface addresses and link capabilities over the control sessions. Consider Thunderbolt Bridge, wired Ethernet, Wi-Fi, and other reachable paths. In a three-machine transfer, compare A's paths to C. B's network speed is irrelevant to that choice.
2. **Check the actual route.** Try the most promising candidates first. Bind probes and the file transfer itself to the selected address or interface. Confirm the peer and outgoing interface on the connection carrying the files. A connected cable alone does not establish that traffic will cross it. For link-local addresses, use each endpoint's own interface scope.
3. **Compare transfer speed.** Use link information to prioritize candidates and short, bounded, authenticated probes in the transfer direction to resolve uncertainty. Compare effective throughput with encryption and transport overhead included. Keep setup inexpensive for small copies and avoid a full tree scan. Never select a slower path simply because it connected first.
4. **Report the selection.** Show the data interface and transport separately from the SSH control connection. If a preferred path fails during setup, try the next fastest eligible path and explain the fallback. If an active stream breaks, stop safely and renegotiate before retrying. Never publish a partial copy or silently route file data through a third machine.

Test with SSH over Wi-Fi and a faster Thunderbolt link between the endpoints. Confirm that payload bytes use the cable. Repeat with the cable unplugged, a connected but unreachable bridge, and a reachable bridge slower than another path. For the three-machine case, give only A and C a shared cable. B must still choose that link. Exercise these decisions with simulated routes first and validate real interface counters and time through receiver acknowledgment on hardware.

## Interfaces for network support

Keep these boundaries when adding remote execution.

- **Plan.** Represent the source and destination independently in one transfer plan. Keep the controller's location separate. The planner must handle two remote operands without trying to open either path on the controller.
- **Endpoint sessions.** Give local and SSH endpoints the same operations for preparation, startup, progress, cancellation, and completion. The controller coordinates sessions through these operations.
- **Route selection.** Keep discovery and ranking separate from opening the data stream. Rank each combination of network path and transport. A single transport can run over several interfaces. Adding another transport should leave the planner and copy engine unchanged.
- **Stream.** Give the sender a writer and the receiver a reader. Keep SSH setup, socket selection, and terminal output outside the copy engine. The controller must be able to coordinate two endpoints without owning either end of the payload stream.
- **Results.** Track source and destination results separately. A successful SSH exit or end of stream alone cannot establish that the copy succeeded.

Test all four placements in the planner from the start. Use simulated endpoints to verify that B can start, monitor, and cancel an A-to-C transfer without reading payload bytes. Until direct remote-to-remote transfer is implemented, reject that plan before changing either host. When implemented, test with B able to reach both hosts over SSH, no SSH credentials shared between A and C, and both reachable and blocked data routes.

## Remote completion and verification

Frame the end of a payload explicitly so SSH can stay open for control messages. The source reports completion and the destination reports a prepared copy with matching counts. Only then can the controller authorize publication. The destination acknowledges the no-replace rename. If the final acknowledgment is lost, report an unknown outcome and check the destination before retrying.

Measure elapsed time through the destination's acknowledgment. Report [independent verification](verification.md) separately.

For receiver experiments, hold the archive fixed and compare 1, 2, 4, and 8 writers. Resolve hard links in order and apply directory metadata after writing the children. Include large files, small files, mixed trees, interrupted peers, and full destinations in the tests.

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
