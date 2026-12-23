#ifndef WHISK_H
#define WHISK_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* The Whisk engine for the Mac app. All text is UTF-8, and all inputs are
 * borrowed for the call.
 *
 * Use one job for each copy, sync, listing, or preview. Its calls can take
 * long, so make them on a worker thread, one at a time. Only
 * whisk_job_progress and whisk_job_cancel may overlap another call. Keep the
 * job until every call has returned.
 *
 * Every char * result is JSON to release once with whisk_free. NULL or
 * {"error":text,"cancelled":bool} means failure. It also ends the job, unless
 * it comes from whisk_job_progress or whisk_skipped_page. */
typedef struct WhiskJob WhiskJob;
WhiskJob *whisk_job_new(void);
void whisk_job_cancel(const WhiskJob *job);
void whisk_job_free(WhiskJob *job);
void whisk_free(char *json);

/* {phase:"Preparing"|"Syncing",items,bytes,itemsDone,bytesDone,waiting}.
 * Preparing counts the items found so far. waiting is null, or the folder that
 * has held up the comparison for two seconds. Only an outcome means that a job
 * is finished. */
char *whisk_job_progress(const WhiskJob *job);

/* A request: {source,destination,mode:"copy"|"update"|"mirror",
 * scope:"all"|[names at the top of the source],quick:bool,verify:bool,
 * excluded:[names],remote?}. Both folders are absolute paths.
 *
 * remote: {host:numeric address,control:path of the checked login's socket,
 * helper:path of whisk-engine,route:"ssh"|"thunderbolt",
 * direction:"push"|"pull"}. The other computer has the destination of a push
 * and the source of a pull. */

/* Copy selected items to names that are free at the destination. Returns the
 * outcome, as whisk_apply does. */
char *whisk_copy(const WhiskJob *job, const char *request);

/* Compare without changing anything. Returns {rows,counts:{action:rows},bytes,
 * deletions,conflicts,skipped,skippedConflicts,quickMatches,needsAttention,
 * emptySource,ssh}. ssh: file data goes over SSH, not a cable. */
char *whisk_compare(const WhiskJob *job, const char *request);
/* Leave out all conflicts. Returns the new review, like whisk_compare. */
char *whisk_skip_conflicts(const WhiskJob *job, const char *request, size_t conflicts);

/* Rows of the review: [{action,reason,path,bytes}], at most 1024 at a time.
 * For whisk_action_page, offset counts rows with that action. "Different" means
 * every action but Skip. */
char *whisk_page(const WhiskJob *job, size_t offset, size_t limit);
char *whisk_action_page(const WhiskJob *job, const char *action, size_t offset, size_t limit);
/* {offset,rows}: up to 256 rows from the next place where a path could contain
 * term, which is at least 3 printable ASCII characters in any case. Test every
 * path. An empty action means all rows. */
char *whisk_search_page(const WhiskJob *job, const char *action, const char *term, size_t offset);

/* Make the destination match the review. Repeat its request, and the numbers
 * that the person agreed to. confirm_empty is 1 only if they also agreed to
 * delete everything because the source is empty. Returns the outcome
 * {items,bytes,skippedCount,skippedConflicts,needsAttention,ssh,
 * skipped:[{path,kind}]}, which lists at most the last 256 omissions. After a
 * failure or a cancellation, compare and apply again. */
char *whisk_apply(const WhiskJob *job, const char *request, size_t deletions,
                  uint8_t confirm_empty, size_t skipped_conflicts);
/* Any 1...256 of the items that a review or an outcome leaves out, also after
 * cancellation. */
char *whisk_skipped_page(const WhiskJob *job, size_t offset, size_t limit);

/* A folder on another computer: [{name,directory,symlink,size,seconds,nanos,
 * version}]. Use a pull remote with route "ssh". version is null for anything
 * but a plain file. */
char *whisk_list(const WhiskJob *job, const char *remote, const char *directory);
/* Download one file exactly as listed into output, a private folder with mode
 * 0700. allow_large is 1 only if the person agreed to more than 25 MB
 * (25,000,000 bytes). Returns {bytes}. */
char *whisk_preview(const WhiskJob *job, const char *remote, const char *directory,
                    const char *name, const char *version, uint64_t size,
                    uint8_t allow_large, const char *output);

#ifdef __cplusplus
}
#endif
#endif
