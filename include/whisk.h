#ifndef WHISK_H
#define WHISK_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* One job per review. Blocking calls run on a worker. Only cancel and progress
 * may overlap another call. Keep the job alive until all calls return.
 * Release each non-null returned UTF-8 JSON string once with whisk_free.
 * NULL or {"error":string,"cancelled":bool,"unpublished":bool} indicates failure.
 * Only unpublished=true from execute confirms that nothing was published
 * and no private job remains. Otherwise retain the ID for inspection.
 * Never retry execution. */
typedef struct WhiskJob WhiskJob;
WhiskJob *whisk_job_new_v1(void);
/* Snapshot: {phase:Preparing|Staging|Publishing|Verifying,entries,bytes,
 * processed,published}. Preparing entries count comparison rows, then rows
 * checked for execution. Logical staging bytes can adjust on retry or skip.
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

/* request: {source,destination,mode:"copy"|"update"|"mirror",
 * scope:"all"|[literal names],quick:bool,verify:bool,excluded:[names],
 * revisions:[source uint64,destination uint64], optional remote:{host:numericIP,
 * control:absoluteSocket,helper:absoluteExecutable,route:"ssh"|"thunderbolt",
 * direction:"push"|"pull"}}. Repeat the live request
 * at both approval and execution. All inputs are borrowed for the call.
 * Compare returns {rows,counts,bytes,deletions,conflicts,skipped,quickMatches,
 * quickAvailable,emptySource}. Pages are arrays of {action,reason,path,bytes}.
 * limit must be 1...1024. Paths must be UTF-8. */
char *whisk_compare(const WhiskJob *job, const char *request);
char *whisk_page(const WhiskJob *job, size_t offset, size_t limit);
/* Same rows and limits. Offset counts matches of this exact action in review
 * order. Filtering affects display only; approval covers the whole plan. */
char *whisk_action_page(const WhiskJob *job, const char *action, size_t offset, size_t limit);
/* Approval consumes the review and returns {id}. Consent is specific to this
 * review. Use 0 or 1 for booleans. Execution consumes approval on every attempt.
 * Recovery must be private, on the destination volume, and outside both trees.
 * Receipt: {planned,bytes,published,publishedBytes,staged,uncertain,complete,pending,
 * skippedCount,sourceChanged,skipped:[{path,kind}]}. skipped contains the last
 * 256 entries at most. skippedCount and sourceChanged (any missing or changed
 * source) cover the full list. Only complete=true confirms publication. */
char *whisk_approve(const WhiskJob *job, const char *request, uint8_t quiescent,
                    size_t deletions, uint8_t confirm_empty);
char *whisk_execute(const WhiskJob *job, const char *request, const char *recovery);
/* After execute or inspect returns a receipt, page all skipped paths and
 * types in journal order on the same handle. Limit: 1...256. Read-only. */
char *whisk_skipped_page(const WhiskJob *job, size_t offset, size_t limit);
/* Approved upload: pass two NULLs once to prepare private storage using the
 * approved session. Persist the returned path before execute. On a fresh job,
 * supply the pinned push peer and destination for read-only lookup. */
char *whisk_remote_recovery(const WhiskJob *job, const char *remote, const char *destination);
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
char *whisk_acknowledge_interrupted_copy(const WhiskJob *job, const char *id, uint8_t confirmed);

#ifdef __cplusplus
}
#endif
#endif
