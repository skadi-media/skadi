---
title: Download buffer
description: Let the download worker download and seed on a separate folder, and copy finished files to the library in one write.
---

A torrent writes a file in many small pieces, in whatever order its peers send
them. On a full or busy library volume such a file ends up in hundreds or
thousands of pieces, and the downloads compete with playback for the disks.

With a **download buffer** the worker downloads and seeds in a separate folder.
When a download is finished, the worker copies its files to `downloads/complete`
on the library volume in one sequential write, then reports it complete; the
importer hard-links from there as before. The library gets each file in one
pass, and the torrent goes on seeding from the buffer copy.

The buffer is off by default. Without it, nothing changes.

## Turn it on

In `deploy/.env`:

```sh
# A host folder for the buffer; the worker sees it at /buffer.
SKADI_BUFFER_SOURCE=/srv/skadi-buffer
# Optional limits, in GB (decimal). Empty uses the default.
SKADI_WORKER_BUFFER_MIN_FREE_GB= # free space to keep, default 20; 0 = no floor
```

Create the folder first, writable by the worker's `PUID:PGID` (the server runs
as the same user), then recreate the worker and the server containers. The
server mounts the buffer too, for the audiobook join (below); it writes only
under `.skadi-join` in it.

- New downloads download and seed in the buffer. Downloads that started on the
  library volume finish there.
- The worker's session state moves to the buffer. On the first start it is
  copied from the old session folder, so existing seeds are not checked again.
- A copy is written under a temporary name beside its target, checked by size,
  then renamed. One copy runs at a time. A restart in the middle of a copy
  starts that copy again.

## Limits

Each media type has a **share** of the buffer: what its downloads may hold,
downloading and seeding. The defaults are films 30 GB, TV 50 GB and audiobooks
20 GB. Set them in **Downloads → Settings**, or with
`SKADI_WORKER_BUFFER_SHARE_MOVIE_GB`, `_TV_GB` and `_AUDIOBOOK_GB` in the
worker's environment, which win at each worker start. `0` is no cap for that
type. The worker applies a change within a few seconds.

The buffer also has one **free-space floor** for all types (what must stay free
on its disk, counting what downloads still have to fetch). The first limit
reached applies.

- A new download that does not fit waits, still queued, until there is room.
  It checks again every 10 seconds (`SKADI_WORKER_ROOM_CHECK_SECS`, setting
  `worker.room_check_secs`), and logs why it waits when the reason changes and
  at most once a minute.
- To make room, the worker evicts the oldest seeding copies of the same type
  first. An evicted torrent stops seeding; the library copy stays. Nothing that
  is still downloading or being copied is evicted, and nothing of another type.
- At the seed limit, the buffer copy is deleted; the library copy stays.
- A download that can **never** fit (bigger than its type's share, or than the
  buffer with everything in it gone) does not start. Its job shows as
  `buffer_too_small` on the Downloads page, with the sizes and the share. Raise
  the share, free space or move the buffer, then press **Resume** to try it
  again. Its release is not blocklisted.

Shares that add up to more than the disk are allowed: the floor still keeps the
disk from filling.

The worker logs the buffer's use per type and its limits at start, when it
admits a download, when the shares change, and every 10 minutes.

`SKADI_WORKER_BUFFER_MAX_GB`, the single size cap before the shares, is no
longer read; the worker logs a warning when it is still set.

## Where to put the buffer

Any folder the worker can write works. The trade-offs, in short:

| Buffer on | Good | Watch out |
|---|---|---|
| A local drive (bind mount) | Fast, keeps all download writes off the library | Its size limits what can seed at once |
| A separate NFS share | Uses other disks, a clean empty share stays unfragmented | Network round trips for every piece; mount it on the host first |
| A Kubernetes PVC | Fits a cluster deployment | Use `ReadWriteOnce` on fast storage; the worker pod alone mounts it |

The buffer is worth it only when it is a different disk, or at least a
different, emptier volume, than the library. On the same full volume a copy
still writes the file in one pass, but downloading still loads the library's
disks.

### A local drive

```sh
SKADI_BUFFER_SOURCE=/srv/skadi-buffer
```

On Docker Desktop, a folder on the host's own disk is a bind mount through the
VM. How its I/O compares with a named Docker volume inside the VM is not
measured yet.

### An NFS share

Mount the share on the host (for example at `/mnt/skadi-buffer`, with
`nfsvers=4`), then point the source at the mount point:

```sh
SKADI_BUFFER_SOURCE=/mnt/skadi-buffer
```

Use a share of its own, not a folder on the library export: the point is to keep
the library's disks free of download writes.

### A Kubernetes PVC

Skadi ships no Kubernetes manifests; this is the shape for a deployment of your
own. Mount a claim into the worker container only, and set the worker setting to
the mount path:

```yaml
volumes:
  - name: download-buffer
    persistentVolumeClaim:
      claimName: skadi-download-buffer
containers:
  - name: skadi-downloader-worker
    env:
      - name: SKADI_WORKER_BUFFER_DIR
        value: /buffer
      - name: SKADI_WORKER_BUFFER_SHARE_TV_GB
        value: "50"
    volumeMounts:
      - name: download-buffer
        mountPath: /buffer
```

## Audiobook joins

The join of a multi-file audiobook into one M4B (see *How-to → Audiobooks*)
works in the buffer when one is set: ffmpeg writes the M4B under `.skadi-join`
in the buffer, and its length is checked there. Only then is it copied to the
book's folder in the library in one sequential write (a temporary name, a size
check, a rename), the book points at it, and the parts move to the holding
folder on the library volume. The buffer copy is removed after the copy, and
after a failure. Leftovers from a restart are cleared when the server starts.

A join counts against the buffer's free-space floor
(`SKADI_WORKER_BUFFER_MIN_FREE_GB`), not against the shares per type. A join
that would take the buffer below its floor does not start: it is tried again
later, and its reason is on the book's trace stream (`join_waiting`).

Without a buffer, the join works beside the book, in the library.

## Turn it off

Clear `SKADI_BUFFER_SOURCE` and recreate the worker. Jobs that were downloading
in the buffer need the buffer folder to finish: let them finish, or remove them,
before you turn it off.
