---
title: Operations runbook (deploy stack)
description: Run, upgrade, roll back and recover the Docker Compose deploy stack.
---

The production appliance is the Docker Compose stack under
[`deploy/`](https://github.com/skadi-media/skadi/tree/main/deploy); its README
is the authoritative setup guide. This page is the short day-2 runbook — what
to run, what to expect, and how to recover — for the two ways the stack is
driven:

| Entry point | Compose project | What it is |
|---|---|---|
| `angreal deploy …` | `skadi` | production on the Docker Desktop host, library over NFS |
| `angreal lab …` | `skadi-lab` | isolated second copy for experiments — no VPN, local storage |

`angreal tree` lists every command. Nothing in `angreal lab` can address the
production project; `angreal lab reset` is the only `down -v` that exists.

## Health

The daemon's only health route is **`GET /api/v1/health`** (unauthenticated,
liveness only — it does not ping the database). A bare `/health` is answered by
the web UI's single-page-app fallback with `200` and `index.html`, so it proves
nothing. `/api/v1/health/checks` (bearer token required) is the diagnostics
view: one entry per check with an `id`, a `label`, a `severity`
(`ok`/`warn`/`error`), a `message`, a `remediation` (how to fix it; `null` when
ok) and `checked_at`. The route reads stored results and does not probe. The
daemon runs the checks in the background: the local checks every 30 s, the
indexers and download clients every 5 minutes. A check that has not run yet has
the severity `pending` and `checked_at: null`. To run the checks now, send
`POST /api/v1/health/checks/run` (admin only; add `?id=<check id>` for one
check).

These checks can give a warning: `disk-space` when 75 % to 90 % of the library
filesystem is used (more than 90 % is an error); an indexer or a download
client that answers in more than 20 s, or whose recent searches fail (the last
search, or one search in four); a domain worker that stopped unexpectedly one or
two times (three times is an error); and the `indexers` and `download-clients`
summaries when some of their members do not work. These conditions are errors:
no indexer, no download client, `library.root` not set (the default `/data` is
not a library that you chose), and an enabled domain with no usable folder under
the library root (`root:<domain>`).

Neither the daemon nor the worker has a compose `healthcheck`; only
gluetun, flaresolverr and postgres do — `docker compose ps` shows those three.

## Bring-up

```sh
angreal deploy init          # deploy/.env with generated secrets; never overwrites
$EDITOR deploy/.env          # VPN values + storage values
angreal deploy up            # up -d, then waits for the daemon
angreal deploy status        # compose ps + health
angreal deploy logs -s gluetun
```

Order is enforced by `depends_on`: postgres healthy → daemon; gluetun healthy
(tunnel up) → flaresolverr + worker. First start waits on the VPN handshake
(1–2 min). The worker then **restores its librqbit session before it claims
anything** — over NFS-on-Wi-Fi that is tens of minutes (28 min for ~370
torrents was measured), on local disk about a minute. It is not hung; watch for
`librqbit session up … restored=N fastresume=true` in the worker log.

## Upgrade / redeploy

```sh
git pull
angreal deploy redeploy                              # daemon: build, force-recreate, prune builder cache
angreal deploy redeploy --service skadi-downloader-worker
```

Never restart gluetun to "fix" things — providers rate-limit reconnects and the
stack has a gentle watchdog for that. Migrations run at daemon start.

## Rollback

Keep the previous image before a risky redeploy, then swap tags back:

```sh
docker tag skadi-downloader-worker:local skadi-downloader-worker:prev    # before
docker tag skadi-downloader-worker:prev skadi-downloader-worker:local    # rollback
cd deploy && docker compose up -d --force-recreate skadi-downloader-worker
```

The worker's session + fastresume files live under the library, so a rollback
re-attaches seeds without a full re-hash.

## Poster cache

Skadi serves library posters itself (SKADI-T-0809). The first request for a
poster fetches it once from TheTVDB, TMDB or Audible, through the same client
as metadata lookups, stores a JPEG 342 px wide, and serves it from
`/api/v1/{movies|series|books}/{id}/poster/{hash}` with
`Cache-Control: public, max-age=31536000, immutable`. The hash names the source
URL, so a new poster gets a new URL. At most four posters are fetched at once.
A poster that cannot be fetched is answered with a redirect to the provider's
URL and is not tried again for 15 minutes.

| Setting | Default | Compose |
|---|---|---|
| `posters.cache_dir` | `./posters` | `/data/posters`, the `posters` volume |
| `posters.cache_max_mb` | `1024` | `SKADI_POSTERS_CACHE_MAX_MB` |

The folder is in the daemon's data, never under the library root. About 4,000
items at 20 to 60 kB each is 80 to 250 MB. Past the cap the oldest files are
deleted. It is a cache: deleting the folder or the volume only means the
posters are fetched again, as they are asked for.

## Browser audio stream

Browsers do not play AC3, E-AC3, DTS or TrueHD audio. For such a file the
daemon serves an HLS stream (SKADI-T-0811): the video is copied as it is, one
audio track is converted to stereo AAC, and the stream is cut into segments
of about 6 seconds that start on the file's keyframes. The library file is
only read.

| Route | |
|---|---|
| `GET …/audio-tracks` | The file's audio tracks in stream order: `index`, `codec`, `channels`, `language`, `title`, `default`. |
| `GET …/stream.m3u8?audio=N&session=ID` | The playlist, every segment from the start. `audio` picks the track; without it, the track the file flags as default, else the first (never the first one a browser could decode: in a film with DTS first and commentaries after, that is a commentary). `session` is optional, else one is made and named in `X-Skadi-Stream-Session`. |
| `GET …/stream/{session}/{n}.ts` | Segment `n`, made on demand. |
| `POST …/stream/{session}/end` | The viewer stopped. |

`…` is `/api/v1/movies/{id}/editions/{eid}` or
`/api/v1/series/{id}/episodes/{eid}`. Every role may use them; the household
policy hides a title as it does for `…/video`.

The image's ffmpeg is a minimal static build; it has the demuxers, audio
decoders and muxers the stream needs (see the Dockerfile's ffmpeg stage).
ffmpeg 6 and later read `-segment_times` as durations from the first video
packet, earlier versions as timestamps; the daemon asks `ffmpeg -version` once
and writes them the way it reads them.

Before the first segment, the daemon finds the keyframes of the file. It reads
them from the index of an MKV file, in about a second. For an MP4, or an MKV
with no usable index, it seeks through the file, which can take 20 seconds on a
network share. It saves the result in the database (`stream_probes`) until the
file changes. The log line `stream keyframes` gives the source (`index` or
`seeks`) and the time (SKADI-T-0840).

Segments are made by ffmpeg on demand, from the asked segment on, so a seek
does not wait for the segments before it. One ffmpeg runs per file and track
for all its viewers (two when viewers are far apart). It stops when it is 10
segments past what was asked of it, or when no one has asked for 45 seconds.

| Setting | Default | |
|---|---|---|
| `playback.hls_dir` | empty | Segments go in `.skadi-hls` under it. Empty: under the download buffer (`/buffer`) when it is set, else the system's temporary folder. |
| `playback.hls_idle_mins` | `15` | Segments older than this, and sessions not heard from in this time, are deleted. |
| `playback.hls_max_gb` | `20` | Past it the oldest segments are deleted; `0` is no cap. |
| `playback.hls_min_free_gb` | `20` | Under this free space on the folder's disk no segment is made, and the request answers 503 with the reason. |
| `playback.hls_max_streams` | `4` | ffmpeg processes at once. |

The web player reads the file's tracks from `…/audio-tracks` (the scan's list
when that fails) and plays the file's default track: the one it flags, else
the first. It uses the stream when the browser cannot decode that track, by
the browser's own `canPlayType`, even if a later track would play: that can be
a commentary (SKADI-T-0812). It also uses the stream for any other track chosen
in the player, whose picker shows each track's title, language, codec and
channel layout. Other files play from `…/video`
as before. It plays the stream with hls.js (vendored, Apache-2.0) where the
browser has no native HLS, and ends the session when the viewer leaves.

Nothing lingers: a session's segments are deleted when its viewer ends it and
no one else watches the same file and track; a sweep every 30 seconds deletes
segments and sessions past the idle limit; startup and shutdown clear
`.skadi-hls`. Only that folder is touched.

## Tailscale direct connections

With the `tailscale` profile on, the node's WireGuard port, `41642/udp` by
default, is published on the host, so devices at home connect to the node
directly instead of through a Tailscale relay. Setup and the reasons are in the
deploy README, under "Direct connections".

```sh
# deploy/.env: TAILSCALE_WG_PORT=<port> to move it, TAILSCALE_WG_PUBLISH=false to turn it off
angreal deploy up
docker compose --profile tailscale up -d --force-recreate --no-deps tailscale tailscale-http-redirect
docker compose exec tailscale tailscale serve status    # still "tailnet only"
```

On a device at home, `tailscale status` must show the node as
`active; direct <host LAN address>:41642`, not `relay "<region>"`. For direct
connections from outside, forward the same UDP port on the router to the host.
Allow the port in the host firewall. The port must differ from the host's own
Tailscale port (41641 on a host that runs Tailscale); `angreal deploy up` stops
before changing anything when something else holds it.

## Stopping containers

Neither binary handles `SIGTERM` yet (the daemon only listens for Ctrl-C), so
`docker stop` always waits the full timeout and then kills. Use
`docker stop -t 5 <container>` for a quick, safe stop: the librqbit session file
is written incrementally and fastresume bitfields are per torrent, so a kill
loses at most the pieces in flight.

## Recovery runbooks

**"Pool overlaps with other one on this address space" on `up`.** An orphaned
network still owns the project's subnet after an interrupted teardown.
`docker network ls`, inspect the candidates, confirm the orphan has no
containers (`docker network inspect -f '{{len .Containers}}' <name>`), then
`docker network rm <name>` and re-run `up` from `deploy/`.

**Container stuck `Dead` / "removal already in progress".** `docker rm -f`
will not clear it; restart Docker Desktop (the daemon drops Dead containers on
restart). That service is down until then.

**Restarting Docker Desktop from the CLI.** Quit it, wait until `docker info`
fails *and* the Docker process has exited, then relaunch (`open -a Docker`) and
wait for `docker info` to succeed. Relaunching too early races the VM and leaves
it down — use the GUI if that happens. Containers with
`restart: unless-stopped` come back on their own; verify with
`angreal deploy status`.

**Cloudflare-fronted indexers all failing ("error decoding torrent").** The
solver is down: check `flaresolverr` in `docker compose ps`; autoheal restarts
it when its healthcheck fails, the vpn-watchdog restarts it with gluetun.

**How FlareSolverr is used.** A solve may take `flaresolverr_timeout_secs`
(default 180 s; through the VPN one took over three minutes). Its cookies and
browser user agent are kept for that tracker and sent on later requests until
the cookies expire or the tracker challenges again, which starts one new
solve. Only one solve runs per tracker; other searches of it wait for that
solve. A solve that outlasts a search (the hunter gives one indexer 90 s) still
finishes, and the next search uses its clearance. The search trace says per
indexer `kept clearance`, `new solve (N s)`, `solved by another search` or
`not solved: <why>`.

**An indexer is resting.** Skadi waits at least 2 s between two searches of
one indexer (config `indexer_min_gap_secs`, or `min_gap_secs` in the indexer's
own settings). After an HTTP 429 the indexer rests for the tracker's
`Retry-After`, or 1, 2, 4 … minutes (at most an hour) without one; after three
failures in a row (403, TLS errors, timeouts) it rests 5, 15, 45 minutes and
so on, at most 6 h. A success ends the back-off. A resting indexer is not
searched; the search trace lists it as `resting until … (rate limited)` or
`(failing)`, and `GET /api/v1/indexers/health` shows `resting_until`,
`rest_reason` and `rest_error`. The rest is stored, so a restart does not end
it.

**How often an item is searched.** After a search finds nothing suitable, an
item waits 6 h, then 12 h, 24 h, and 72 h after each further miss before the
sweep searches it again. An upgrade search and a season-pack search wait on the
same ladder; their wait is kept in memory, so a restart ends it, and a change
to the item (its titles, ids, profile or the quality it holds) or a new episode
in the season ends it too. A search you start by hand runs at once. A season
pack and an episode of the same season are not searched at the same time.

A film, episode or book that failed keeps its wait in the database, with a
fingerprint of what it searched for. The next sweep searches it at once, with
no wait, when what the search asks for or accepts changed: its titles or
aliases, year, external ids, original language or quality profile (the profile
it is assigned, not an edit of the profile's own settings). Setting it, its
season or its series to monitored again does the same. The attempt count stays,
so a further miss waits on the next step of the ladder. A metadata refresh that
changes none of these, a tag change, and a new or enabled indexer leave every
wait as it is. A failure written by 0.2.8 or older has no fingerprint and waits out
its time.

A bulk edit makes many items due at once: changing the profile of a whole
library starts one search for each failed item in it, plus one season-pack
search for each season with three or more unsatisfied episodes, all at the
next sweep. The sweep runs `sweep_max_concurrent` (8) at a time, and each
indexer's own pacing spreads them further.

**Database backup / restore.**

```sh
cd deploy
docker compose exec -T postgres pg_dump -U skadi -Fc skadi > skadi-$(date -u +%Y%m%dT%H%M%SZ).dump
docker compose exec -T postgres pg_restore -U skadi -d skadi --clean --if-exists --no-owner < skadi-<stamp>.dump
```

Stop the daemon and worker before a restore. The `postgres-backup` sidecar also
takes a verified daily dump and keeps the newest 14.

## Lab

`angreal lab up` needs Docker running; it builds `:lab` images (or
`--from-prod` re-tags the running ones) and serves the API on
`http://127.0.0.1:8091` with the token in `deploy/.env.lab`. The three
`STORAGE_NFS_* not set` warnings it prints are harmless — the overlay replaces
those volumes. See the lab section of `deploy/README.md` for the synthetic
library and the memory knobs.
