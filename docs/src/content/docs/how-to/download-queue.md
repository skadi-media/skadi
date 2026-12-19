---
title: Download queue
description: Slots per media type, and how a download with no progress is set aside and tried again.
---

The download worker keeps one queue per media type: films, TV and audiobooks.

## Slots

Each type has its own number of slots: the most downloads of that type at
once. The defaults are films 2, TV 4 and audiobooks 2. Set them in
**Downloads → Settings** (`worker.slots_movie`, `worker.slots_tv`,
`worker.slots_audiobook`). The total is their sum; there is no other cap.

- A type's slots are kept for it. When it has nothing queued, its slots stay
  empty; another type does not use them.
- Within a type, the worker claims the highest priority first, then the one
  that has waited longest. Moving a row up, down or to the top moves it among
  the rows of its own type.
- A download with no media type waits in the film queue.

## A download with no progress

A download that makes no progress is **set aside**: its slot goes to the next
download of its type at once, and it comes back later.

- Nothing fetched for 30 minutes since the claim (no metadata, or no peers):
  set aside (`worker.set_aside_unstarted_mins`).
- No byte fetched for 2 hours once some data was: set aside
  (`worker.set_aside_stalled_mins`).
- It waits 1 hour, then goes back to the end of its type's queue
  (`worker.set_aside_wait_mins`). The wait doubles each time it is set aside
  again without progress: 1, 2, 4, 8 hours.
- A try that fetched data starts the count again.
- The 5th set-aside in a row stops it for good, with the reason on the row
  (`worker.set_aside_tries`). Skadi then gives up on the release as when its
  stall clock does: the transfer and its data go, the release is blocklisted
  and the item is searched again.
- The data already fetched stays on disk for the next try.

Progress is any byte fetched, not a speed: a slow download that keeps
fetching is never set aside. The time the client spends checking the files it
has does not count.

## Giving up on a release

Skadi's stall clock and its lifetime cap count only the time a download holds
a slot. Time waiting in the queue, set aside, or held for buffer room does not
count. A download held as `buffer_too_small` is never given up on.

## On the Downloads page

- A queued row shows its place in its type's queue: `#1 TV` is the next TV
  download the worker claims. The queue moves stay within the type.
- A set-aside row has a **Set aside** badge and a line with the reason, how
  many times in a row, and when it comes back. **Bring back now** (the resume
  button) puts it back in the queue now; it keeps its count. **Resume All**
  leaves set-aside rows to their wait.
- A download stopped after its last set-aside has a **Gave up** badge and its
  reason.
- **Settings** has the slots of each type and their total, and the buffer
  share of each type. The hint under a share says where it is set: the worker's
  environment (`SKADI_WORKER_BUFFER_SHARE_*_GB`, which wins at each worker
  start), these settings, or the default.

## One download per item

A search for an item that still has a download in flight (queued, in a slot,
paused, set aside or held for buffer room) grabs nothing new: the run
re-attaches to that download and watches it to its end. So a run that ends
while its download waits, at the monitor's 20-hour limit or at a restart,
does not lead to a second download of the item.

A download that finished after its run ended, and that nothing has imported
yet, comes first: the next search for the item re-attaches to it and imports
it. The trace says `re-attached to the download of "…" (completed, not
imported)`. Each download is imported once: one with an import outcome
(imported or failed) is not taken up again, nor is one whose release is
blocklisted. An upgrade search does not take up a finished download, since
the item is already in the library. A failed or given-up download does not
count: the item is searched as before.

## Season packs

A season pack places each of its episodes that the library lacks. An episode
the library already has is replaced only when the pack's copy ranks higher
under the series' quality profile: a higher quality, or the same quality and a
higher custom-format score. Otherwise the library copy stays, and the import
lists the file as kept with the reason (`kept S01E02: the library copy
(WEBDL-1080p) is as good as or better than this file (HDTV-720p)`). An episode
with no recorded quality is always replaced. The quality of a file is read from
its name, else from the pack's folder name. The import preview shows the same
decisions. A pack whose every episode is kept is not a failed import.
