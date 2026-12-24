---
title: Playable sound track
description: Add an AC3 copy of a DTS or TrueHD main track, so phones and TVs play the film and not a commentary.
---

A Blu-ray copy often has DTS or TrueHD as its main sound track, and
commentaries in AC3 after it. A phone cannot decode DTS, and many TVs cannot.
Their players then play the first track they can decode, which is a
commentary.

Skadi adds one sound track to such a file: an AC3 copy of the main track,
directly after it. The first track a phone can decode is then the film.

## What changes in the file

- One new sound track: AC3, with the channels of the main track, at most 5.1.
  Its title is `AC3 5.1 (added by Skadi)`, and it has the language of the main
  track.
- The main track stays, and keeps its default flag. A player that decodes it
  plays it as before.
- The video, the other sound tracks, the subtitles and the chapters are
  copied. Nothing else is encoded again.
- The file grows by about 100 to 300 MB for a film.

## Which files

- A film or an episode that Skadi imports, when its main sound track is DTS,
  TrueHD or MLP. The main track is the one the file flags as default, else the
  first.
- Only MKV and MP4 files.
- Not a file that already has a track that does the job: one in the language
  of the main track, with as many channels (5.1 is enough for a 7.1 main
  track), that is not a commentary. So a file is changed one time only.
- The files that were in the library before get it only when an admin starts
  it: see "The files already in the library".

## How it runs

The work is a background job after the import. It writes a new file under a
hidden name in the same folder, reads the new file back, and then puts it in
the place of the old one. The old file is never written to:

- A failure removes the new file and keeps the old one. The job tries again
  after a day, three times in all.
- A copy of the old file that still seeds (a hard link in the download folder)
  keeps its data, so the torrent is not damaged. It uses its own disk space
  from then on, until the seed ends.
- The volume needs room for a second copy of the file while the job runs. With
  less room the file waits.

One file is changed at a time, films and episodes together. A running file
shows in **Activity** at the stage `adding audio`. The result is in the trace
of the film or the episode: `audio_track_added`, `audio_track_skipped` (with
the reason) or `audio_track_failed`.

## The files already in the library

Nothing changes these files until an admin says so.

**Settings → Library details** has a **Playable sound track** section, for the
admin only:

- It says how many films and episodes may need the track, and their size
  together. The count is from the records: a file whose first sound track is
  DTS, TrueHD or MLP, in MKV or MP4. No file is read for it.
- **Add the track to N files** queues them. The job takes them one at a time,
  as it does for an import. A file that turns out not to need the track (it
  has a track that does the job) is counted as "not needed" and is not
  changed.
- **Stop** takes the waiting files off the queue. A file that is running ends
  its run.
- The section shows how many wait, are done, were not needed, and failed, with
  the reason for each failure. A new start tries the failed files again.

The queue is kept in the database, so a pass goes on after a restart.

For one film or one show: its page has **Add a playable sound track** on the
**Manage** tab.

The API: `GET /api/v1/library/audio-tracks`, `POST
/api/v1/library/audio-tracks/run` (body `kind`: `movie` or `series`, and
`parent`: the movie id or the series id; no body: every file) and `POST
/api/v1/library/audio-tracks/stop`. Admin only.

## Settings

| Key | Default | What it does |
|---|---|---|
| `import.add_playable_audio` | on | Turns the job on or off. Files that were queued wait while it is off. |
| `import.add_playable_audio_concurrency` | 1 | How many files are changed at the same time, from 1 to 4. Each run reads and writes a whole file on the library volume. |

## The browser

A browser does not decode AC3 either. The web player has its own answer: it
plays such a file from a stream that the server converts to AAC while you
watch. This job does not change that.
