---
title: Library check
description: Keep the database in step with the files on disk.
---

Files can leave the library without Skadi: a cleanup on the storage host, a
folder deleted by hand. The library check finds the episodes, film editions and
audiobook editions whose file is gone, and stops them claiming it.

## On the page

Settings → Library details has a **Library check** section, for the admin
only:

- when the check last ran for each kind, and what it did, or why it changed
  nothing;
- the items it set to Missing, with the file they had;
- the files waiting for a confirm, each with the item it matches and where the
  library's naming would put it, a **Confirm** button, and **Confirm all** for
  every matched file;
- **Check now**;
- the unmonitor setting and the folders to skip.

## What it does

An item whose file is not on disk is set to **Missing**. Its file path,
quality, score and media info are cleared. By default it is also unmonitored,
so Skadi does not search for it again. A film is monitored as a whole: it
stays monitored while another of its editions still has a file, and is
unmonitored when none has.

An audiobook of many files is gone only when none of its files is found.

The check never deletes or moves a file.

## When it runs

- At the end of each storage pass (`storage.sweep.interval_hours`, every 24
  hours by default).
- When an admin asks: `POST /api/v1/library/check/run`. The answer lists what
  each kind's run changed.

`GET /api/v1/library/check` gives the newest run of each kind and the items
the check has set to Missing, newest first. Both calls are admin only.

## Files with no item

The storage pass also lists the media files in the library folders that no
item holds. The check matches each one to its episode, film edition or
audiobook edition by the library's own naming:

- the series, film or book by its folder: a `{tmdb-…}`, `{tvdb-…}` or ASIN
  tag, else its title and year;
- the episode by the file name, else by the season folder and the number in
  the name (an absolute number such as `004` in `Season_01` is S01E04, or the
  episode with that absolute number);
- the film edition by the folder below the film (`theatrical`, `extended`);
- an audiobook by its folder: a book of many files is one entry.

Only an item already in the library, with no file, is matched. The check
creates no series, films or books.

Each file is listed with the item it matches, or "no match" and why, and with
the path the library's naming would give it. **Nothing is imported until an
admin confirms it**, one file or all matched files. A confirmed file is
imported at the path where it is: no copy, no move, no rename, even when the
naming path differs. It gets its quality, its media info and its storage row,
and leaves the list.

An audiobook of several audio files is then queued to be joined into one M4B,
as after a library import (see Audiobooks). The join follows its own rules and
moves the parts to the holding folder once it has checked the M4B. A
single-file book, and a folder of one M4B beside other audio, are not queued.

- `GET /api/v1/library/check/orphans` lists them.
- `POST /api/v1/library/check/orphans/confirm` with `{"paths": [...]}` or
  `{"all": true}` imports them. Each file is matched again first.

Files in the folders of `library.check.skip_folders` (default
`audiobook/_review`) are neither listed nor imported.

## Safety

A library that is not mounted looks like one where every file was deleted. So
the check changes nothing, and says why, when:

- the library folder is missing or empty, or the root marker is missing when
  `library.require_root_marker` is on;
- a pass did not finish;
- more than `library.check.max_gone_percent` (10 by default) of the files it
  read in one run were not found.

A file counts as gone only when the system says it does not exist. A file that
cannot be read, or does not answer in time, changes nothing.

If you removed many files on purpose, raise `library.check.max_gone_percent`,
run the check, and set it back.

## Settings

| Key | Default | |
|---|---|---|
| `library.check.unmonitor_gone` | `true` | Unmonitor an item whose file is gone. |
| `library.check.max_gone_percent` | `10` | The most files, in percent, that may be gone in one run before the check refuses. |
| `library.check.skip_folders` | `audiobook/_review` | Folders under the library root that the check skips, separated by commas. |

Each change is logged (`library check: set to Missing`) with the item, the old
path and the reason, and kept with its run.
