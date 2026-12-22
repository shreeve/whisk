#ifndef WHISK_H
#define WHISK_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* One job per comparison, including its optional reduced review. Blocking
 * calls run on a worker. Only cancel and progress
 * may overlap another call. Keep the job alive until all calls return.
 * Release each non-null returned UTF-8 JSON string once with whisk_free.
 * NULL or {"error":string,"cancelled":bool,"unpublished":bool} indicates failure.
 * Only unpublished=true from execute confirms that nothing was published
 * and no private job remains. Otherwise retain the ID for inspection.
 * Never retry execution. */
typedef struct WhiskJob WhiskJob;
WhiskJob *whisk_job_new_v1(void);
/* Snapshot: {phase:Preparing|Streaming|Staging|Publishing|Verifying,entries,bytes,
 * processed,published,waiting}. waiting is null, or the relative folder that has
 * held up a local comparison for two seconds. Preparing entries count comparison rows, then rows
 * checked for execution. Logical staging bytes can adjust on retry or skip.
 * Streaming counts work discovered so far. Do not display a percentage.
 * A snapshot never confirms completion. */
char *whisk_job_progress(const WhiskJob *job);
void whisk_job_cancel(const WhiskJob *job);
void whisk_job_free(WhiskJob *job);
void whisk_free(char *json);

/* One fresh job per call. remote is the pinned pull endpoint JSON described
 * below with route "ssh". List returns [{name,directory,symlink,size,seconds,nanos,
 * version}]; version is an opaque string for regular files and null otherwise.
 * Preview requires the exact listed name, size, and version. allow_large must
 * be 0 or 1; 1 requires consent above 25,000,000 bytes. Pass a private 0700
 * local output directory. On success {bytes} confirms one 0400 data file.
 * The caller removes the temporary directory on dismissal or failure. */
char *whisk_list(const WhiskJob *job, const char *remote, const char *directory);
char *whisk_preview(const WhiskJob *job, const char *remote, const char *directory,
                    const char *name, const char *version, uint64_t size,
                    uint8_t allow_large, const char *output);

/* request: {source,destination,mode:"copy"|"copyTree"|"update"|"mirror",
 * scope:"all"|[literal names],quick:bool,verify:bool,excluded:[names],
 * revisions:[source uint64,destination uint64], optional remote:{host:numericIP,
 * control:absoluteSocket,helper:absoluteExecutable,route:"ssh"|"thunderbolt",
 * direction:"push"|"pull"}}. Repeat the live request
 * at both approval and execution. All inputs are borrowed for the call.
 * Compare returns {rows,counts,bytes,deletions,conflicts,skipped,skippedConflicts,quickMatches,
 * quickAvailable,emptySource,streaming,ssh}. ssh means file data uses SSH, including
 * when a requested Thunderbolt connection could not be reached. copyTree requires one selected name
 * and no exclusions. With streaming=true only the absent root is reviewed.
 * Save the job ID and location before execute discovers and stages children.
 * Pages are arrays of {action,reason,path,bytes}.
 * limit must be 1...1024. Paths must be UTF-8. */
char *whisk_compare(const WhiskJob *job, const char *request);
/* Consume a blocked review with its exact nonzero conflict count. Recompare
 * the pinned roots and present a new review. No write is approved. */
char *whisk_skip_conflicts(const WhiskJob *job, const char *request, size_t conflicts);
char *whisk_page(const WhiskJob *job, size_t offset, size_t limit);
/* Same rows and limits. "Different" covers every row except Skip. Offset counts matches of this exact action in review
 * order. Filtering affects display only; approval covers the whole plan. */
char *whisk_action_page(const WhiskJob *job, const char *action, size_t offset, size_t limit);
/* Display only: printable ASCII case-insensitive substring, at least 3 bytes.
 * action="" means all rows, "Different" all except Skip. Returns {offset,rows} at the next possible match,
 * up to 256 rows. The caller must still test every returned display path. */
char *whisk_search_page(const WhiskJob *job, const char *action, const char *term, size_t offset);
/* Approval consumes the review and returns {id}. Consent is specific to this
 * review. Confirm skippedConflicts (including withheld aliases) and deletions
 * exactly. Use 0 or 1 for booleans. Execution consumes approval on every attempt.
 * Unless the request verifies contents or uses copyTree, execution is one pass: it
 * writes no recovery files, and an interrupted job is simply compared again.
 * Recovery must be private, on the destination volume, and outside both trees.
 * Receipt: {planned,bytes,published,publishedBytes,staged,uncertain,complete,pending,
 * skippedCount,skippedConflicts,sourceChanged,skipped:[{path,kind}]}. skipped contains the last
 * 256 entries at most. skippedCount and sourceChanged (any missing or changed
 * source) cover the full list. Only complete=true confirms publication. */
char *whisk_approve(const WhiskJob *job, const char *request, uint8_t quiescent,
                    size_t deletions, uint8_t confirm_empty, size_t skipped_conflicts);
/* Copies names that are free at the destination, in one pass and without a review.
 * The receipt adds {ssh}: file data travelled over SSH. */
char *whisk_copy(const WhiskJob *job, const char *request);
char *whisk_execute(const WhiskJob *job, const char *request, const char *recovery);
/* After execute, check_receipt, or inspect returns a receipt, page all skipped paths and
 * types in journal order on the same handle. Limit: 1...256. Read-only.
 * History remains available after cancellation or receipt management until free. */
char *whisk_skipped_page(const WhiskJob *job, size_t offset, size_t limit);
/* Approved upload: pass two NULLs once to prepare private storage using the
 * approved session. Persist the returned path before execute. On a fresh job,
 * supply the pinned push peer and destination for read-only lookup. */
char *whisk_remote_recovery(const WhiskJob *job, const char *remote, const char *destination);
/* Reconcile a lost reply on a fresh job using the same inputs as inspect.
 * Returns the receiver's receipt and supports skipped pages. Grants no
 * recovery actions and does not request display evidence for every row. */
char *whisk_check_receipt(const WhiskJob *job, const char *remote, const char *destination,
                          const char *recovery, const char *id);
/* Inspect on a fresh job. Pass the pinned remote object for SSH pushes;
 * NULL for local receivers (including pulls). Returns a receipt. Rust retains
 * the exact receiver, paths, ID, and private evidence; never rebuild from JSON.
 * After explicit review, pass the same job, ID, and confirmed=1 exactly once.
 * Only a still-pending, unchanged, non-uncertain job may be acknowledged.
 * Success {"acknowledged":true} archives the journal with every private slot.
 * It does not complete, replay, or authorize a transfer. On error inspect anew.
 * Cancel or free to abandon review without releasing the journal interlock. */
char *whisk_inspect(const WhiskJob *job, const char *remote, const char *destination,
                    const char *recovery, const char *id);
/* Same inspected handle, read-only: {path,archive?,archived,disposable,journalBytes,retainedBytes,
 * retainedCount,entries}. Logical sizes, excluding directory sizes and counting
 * each retained inode once. Pages (1...256) list uncertain paths first:
 * {path,action,state,installed,expected,observed?,private?,live?,slot?,retained?}.
 * expected, observed, and private describe metadata. live and retained are
 * observed sizes. slot is relative to path from the info response. */
char *whisk_recovery_info(const WhiskJob *job);
char *whisk_recovery_page(const WhiskJob *job, size_t offset, size_t limit);
/* Each attempt consumes the inspection. Archive requires a still-uncertain
 * pending job; {"archived":true} preserves all evidence and releases its lock.
 * Dispose requires an unchanged, verified complete receipt without private
 * slots; {"disposed":true} removes only that receipt's two logs and folder. */
char *whisk_acknowledge_interrupted_copy(const WhiskJob *job, const char *id, uint8_t confirmed);
char *whisk_archive_uncertain_copy(const WhiskJob *job, const char *id, uint8_t confirmed);
char *whisk_dispose_completed_copy(const WhiskJob *job, const char *id, uint8_t confirmed);

#ifdef __cplusplus
}
#endif
#endif
