---
title: Library check
description: Keep the database in step with the files on disk.
---

Files can leave the library without Skadi: a cleanup on the storage host, a
folder deleted by hand. The library check finds the episodes, film editions and
audiobook editions whose file is gone, and stops them claiming it.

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

Each change is logged (`library check: set to Missing`) with the item, the old
path and the reason, and kept with its run.
