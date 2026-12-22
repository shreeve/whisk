# Mac app layout

These are 2× SwiftUI renders with synthetic Studio and Archive folders.

| State | Light | Dark |
| --- | --- | --- |
| Four selected items, including existing names | [Sync](site/sync-light.webp) | [Sync](site/sync-dark.webp) |
| Three new items | [Copy](site/copy-light.webp) | [Copy](site/copy-dark.webp) |
| Seven changes with two extra files kept | [Preview](site/preview-light.webp) | [Preview](site/preview-dark.webp) |
| Nine changes including two deletions | [Delete extras](site/delete-extras-light.webp) | [Delete extras](site/delete-extras-dark.webp) |

## Layout

When both panes display the same local folder, show **Choose Destination…**. Otherwise, the center of the Copy or Sync button sits on the pane divider. The arrows set direction. The receiving pane gains a To label. Both folder names stay in place.

| View size | Row pitch | Filename | Toolbar height |
| --- | ---: | ---: | ---: |
| Small | 24 pt | 12 pt | 54 pt |
| Medium | 29 pt | 13 pt | 62 pt |
| Large (default) | 35 pt | 14 pt | 72 pt |

Use [`BrowserSize`](../macos/Sources/Theme.swift) for measurements. Row pitch includes the one-point gap. The [toolbar](../macos/Sources/ContentView.swift) stays in place when the transfer bar, result, or log changes the available list height. Size changes preserve selection in both panes. Reviews, confirmation sheets, and warnings keep their text size. Check the browser at its 920 × 520 minimum and at the default 1224 × 760 size in light and dark appearances.

Use this file and the tracked screenshots for the implemented layout.

## Navigation

Keep the last complete folder visible during reads. Block operations on those rows immediately. A fast open should jump directly from the old folder to the new one. A slower read adds a small progress indicator after 150 ms. Never dim or blank the file list for a pending read. After a failed open, refresh the previous folder once and restore surviving checks. Briefly identify the attempted folder and offer Retry or, for local access denials, Choose Folder. Keep the diagnostic in the log. If the refresh also fails, clear stale rows and offer Try Again in the pane. A superseded request must leave the current display untouched.

`ViewTests.testOpeningFolderPreservesTheDisplayedFrameUntilTheListingArrives` compares pixels within one window before, during, and after a directory change. `RemoteTests.testSlowSSHShowsOnlyTheCurrentRequestAndBlocksStaleActions` exercises the delayed indicator and request cancellation over SSH.

## Actions

Copy confirms additions when the selected names are new, unless the user has turned off that prompt. Sync opens a review when any selected name exists. Keep extras by default. Offer deletion in the preview only when it finds extras. Checking the box compares again in the open sheet, marks the affected rows in red, and adds the count to the button. Keep the box checked only if the full count matches the one it showed. Keep the whole-folder confirmation for an empty selection. Option-click skips routine review, keeps extras, and still requires approval for type replacements.
