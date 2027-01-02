# Changelog

All notable changes to this project will be documented in this file.

## [Unreleased]

### Changed
- Web: a film or an episode that needs the browser stream starts sooner (SKADI-T-0840). The server needs the places of the keyframes before it can start, and looked for them with about 500 seeks in an episode: 11 to 16 seconds on a network share. It now reads them from the index that an MKV file has. A file with no usable index, and an MP4, still takes the seeks. The result is saved in the database, so each file takes them one time, until the file changes.

## [0.3.2] - 2026-12-29

### Fixed
- A file with a lot of track data (many audio or subtitle tracks) no longer hangs its `ffprobe` check until the 75 s limit. The server waited for `ffprobe` to exit before it read the output, and `ffprobe` waited for a reader. A season pack of such files ran past the import's time limit and was tried again without end (SKADI-T-0839).

## [0.3.1] - 2026-12-24

### Changed
- Android: the app's text is IBM Plex Sans, as on the web (SKADI-T-0828). Times, sizes and counts that line up are IBM Plex Mono. Posters, covers, cards and chips have the web's corner radii. The font files are in the app, under the SIL Open Font License 1.1 (`assets/licenses/IBM-Plex-OFL.txt`); the app loads no font from the network. Text follows the system font size as before.
- Android: screens change with motion that shows what opened from where (SKADI-T-0827). A different tab fades through. A screen that opens slides in from the end, and slides out on Back. The poster of a tapped film, show or book moves to its place on the title's page, and back on return; this holds from the Movies, TV and Books tabs and from Search. The system back gesture shows the screen below while the finger moves, and a gesture that is let go early keeps the screen. A list or a page that loads shows grey shapes of its layout, not a spinner. With animations turned off in the system settings, screens change with no animation. A film, a show or a book opened from its own tab is now a screen of that tab's stack, as from New, Home and Search.
- Android: five places in the bar, and one of them is Search (SKADI-T-0824). The bar is Home, Movies, TV, Books and Search, with labels at the normal size; before, six items shared it at a smaller size. Search finds films, shows and audiobooks in one list, titles with a file first. For an admin and a contributor, titles that are not in the library follow, each with Add, and the full Add screen is one tap from there. A member finds the titles that the household rules allow. With no connection, Search covers what is on the phone, and a tap plays it. The New tab is now the shelf "New this week" on Home, with the week's count and "See all", which opens the same list. The Add item left the bar.
- Android: Back returns to the screen you came from (SKADI-T-0825). A film, a show or a book opened from New, Home or Wanted opens on top of that screen, and Back returns to it at the same scroll position; before, the app went to that library's tab and Back went to its wall. Each tab keeps what you opened on it. A tap on the selected tab returns to its first screen. Settings, Storage, Server, Downloads and Wanted open in the order you opened them and close in that order. Back from a player returns to the screen that started it, as before. The place survives rotation and a restart of the app by the system (SKADI-A-0008).

### Added
- Android: video progress is the member's, on every device (SKADI-T-0817). The app reports where you are to the server while a film or an episode plays, when the player closes and at the end. Home shows the films and episodes you started on the web, and they resume at the saved place. The phone keeps a copy, so Home and resume work with no connection; a play made offline is sent when the phone reaches the server again, and the later play wins. "Remove from Home" on the phone removes the item on the web as well. The first sync sends the progress the phone held from before, each item with its own play time. Sign-out deletes the video progress from the phone, so the next member sees their own.
- A film or an episode whose main sound track is DTS, TrueHD or MLP gets one more sound track after the import: an AC3 copy of the main track, at most 5.1, directly after it. Phones and many TVs cannot decode DTS and played the first track they could, often a commentary. The file is written again as a new file with every other stream copied, checked, and then put in the place of the old one; the main track and its default flag stay, and a failure keeps the old file. One file at a time. Settings: `import.add_playable_audio` (on by default) and `import.add_playable_audio_concurrency` (1). A running file shows in Activity as "adding audio", and the result is in the item's trace. Only MKV and MP4 files, and only new imports: files already in the library are not changed by this. This adds the table `audio_track_jobs` (a migration runs at start), and the image's ffmpeg gets the AC-3 encoder and the Matroska muxer (SKADI-T-0835, SKADI-A-0007).
- An admin can add the playable sound track to the films and episodes already in the library. Settings → Library details has a "Playable sound track" section: how many files may need it and their size, a start that queues them (one file at a time, the same job as for an import), a stop that takes the waiting files off the queue, and how many wait, are done, were not needed or failed, with the reason. A film's or a show's Manage tab has "Add a playable sound track" for that one. Nothing starts by itself, and a pass goes on after a restart. Routes: `GET /library/audio-tracks`, `POST /library/audio-tracks/run` (`kind`, `parent`), `POST /library/audio-tracks/stop`, admin only. The table `audio_track_jobs` gets the column `origin` (a migration runs at start) (SKADI-T-0836).

## [0.3.0] - 2026-12-23

### Added
- Web: Home is the page to pick up what you left off (SKADI-T-0815). It shows Continue watching, Next episode and New this week, from your own progress on the server, so a play on the phone shows in the browser. A card has "Mark watched" and "Remove from Home". An admin has one status line above the shelves; it opens the Overview, which is now a page under Activity (`/overview`).
- The server keeps playback progress for each household member: where they are in a film or an episode, and whether they finished it. A client reports with `PUT /api/v1/progress/{key}`, reads the member's list with `GET /api/v1/progress`, and takes an item off Home with `DELETE /api/v1/progress/{key}`. Of two reports for one item the later play is kept. Every role may use the routes, for its own progress only; a server with no members keeps one shared list; deleting a member deletes their progress. This adds the table `playback_progress` (a migration runs at start). No client reports yet (SKADI-T-0813).
- Web: the video player reports where you are to the server (while it plays, at a pause, at the end, and when you leave), and resumes from the server's place when that play is later than the browser's. So a film started on another device goes on in the browser, and "Resume at" on a film or show page follows it. With the server out of reach the browser's own place still resumes. What a browser held before is sent once. Audiobooks do not change (SKADI-T-0816).
- An HLS stream of an episode or film edition for browsers that cannot play its audio: the video is copied, one audio track (`?audio=N`) is converted to stereo AAC, and segments are made on demand, from the asked segment on, in `.skadi-hls` on the download buffer's disk (setting `playback.hls_dir`; temporary folder without a buffer). Segments go when the last viewer ends the session, by a sweep after `playback.hls_idle_mins` (15), and at start; `playback.hls_max_gb`, `playback.hls_min_free_gb` and `playback.hls_max_streams` cap them. Without `?audio` the stream plays the file's default-flagged track, else the first. Routes: `…/audio-tracks` (codec, channels, language, title, default), `…/stream.m3u8`, `…/stream/{session}/{n}.ts`, `POST …/stream/{session}/end`, open to every role under the household policy. The image's ffmpeg now has the film containers, the AC-3, E-AC-3, DTS, TrueHD, PCM and WMA decoders, and the segment and MPEG-TS muxers it needs (SKADI-T-0811).
- The web player plays a file whose default audio track (the one the file flags, else the first) the browser cannot decode (AC3, E-AC3, DTS, TrueHD and others, by the browser's own `canPlayType`) from that AAC stream, even when a later track would play, since that can be a commentary, with hls.js 1.7.5 (Apache-2.0, vendored) where the browser has no native HLS. Other files play from the file as before. A file with several audio tracks offers them by title, language, codec and channel layout, and a choice restarts the video on that track at the same time. Leaving the player ends the stream session (SKADI-T-0812).

### Changed
- Web: a library tile is a real link. It opens in a new tab, shows its address on hover, and its link can be copied. Each page has its own browser title ("Movies – Skadi", or the name of the film, show, book or author). The Activity page's heading is "Running" and the New page's heading is "New", so a page's name shows once and matches the sidebar (SKADI-T-0818).
- Web: a library comes back as you left it. The status, genre, text filter, sort and the audiobook "Organize by" mode are in the page address (`/movies?genre=Horror&sort=added:desc`), so a link opens the same list. Back from a film, show or book returns to the same filter and the same scroll position, and "← Library" goes back in history when a tile opened the page (SKADI-T-0819).
- Web: each library has one toolbar row, in the same order: status, genre, sort, filter, Select. Genres are a menu, and the picked genre is one chip that removes it. The toolbar stays under the header while the library scrolls. On a phone it is two rows, and the first posters start in the top third of the screen (SKADI-T-0820).
- Web: a film, show or book page leads with its title, one line of facts and one action: Play or Listen when the title is on disk ("Resume at 41:10" when this browser holds a place in it), "Get it" when it is not. The rest is in tabs: About, Files, History and Manage. Monitor, exclude, delete, the release search and the manual grab are under Manage, which a member and a kid do not have. The backdrop shows at full strength (SKADI-T-0821).
- Web: Settings is in five groups: Sources, Downloads, Library, People and devices, System. The strip shows the groups, then the pages of the group on show, and wraps on a phone. Each address of before opens its page (SKADI-T-0822).
- Web: the gear in the top bar opens an account menu: who is signed in, Preferences, Change password and Sign out. The sidebar's footer shows disk usage only. The page for your own choices is named Preferences, not Settings (SKADI-T-0822).
- Web: the top bar has one search for the whole library, on every page. It finds films, shows and audiobooks (a book also by its author and its series), with the titles on disk first. `/` and Ctrl or Cmd K put the focus in it; the arrows and Enter open a result. For an admin and a contributor, what the catalog has and the library does not follows, and opens the Add page with the search made. "Add media" in the bar is a "+" icon, and the Overview's "Search or add anything" field is gone (SKADI-T-0823).
- Web: `/` goes to the search of the top bar, not to the filter of the page (SKADI-T-0823).
- Web: a page change cross-fades, and the poster of the tile you press grows into the poster of its page and shrinks back on return. A film, show or book opened from its library is drawn at once from the list the library held. A detail page opened by its address shows the shape of the page while it loads, not a spinner. With reduced motion set there is no animation; a browser with no view transitions changes pages as before (SKADI-T-0826).

### Fixed
- A film, episode or book that found nothing is searched at the next sweep, not after its 6/12/24/72 h wait, when what the search asks for changed: its title or alias, year, external ids, quality profile or original language, or the item is set to monitored again. The attempt count stays, so the next miss waits longer. A refresh that changes none of these, and a new or enabled indexer, leave the wait as it is. Applies to failures written from this version on (SKADI-T-0834).
- Challenge-fronted trackers get through FlareSolverr. A solve may take `flaresolverr_timeout_secs` (default 180 s; it was 60 s). Its cookies and user agent are kept per tracker and reused until they expire or the tracker challenges again; one solve runs per tracker and other searches wait for it; a solve outlives the search that started it. The search trace says whether a request used a kept clearance, a new solve, or failed and why (SKADI-T-0833).
- Each indexer is searched at a pace it tolerates. Two searches of one indexer start at least 2 s apart (`indexer_min_gap_secs`, or the indexer's `min_gap_secs`). After HTTP 429 it rests for `Retry-After`, or 1, 2, 4 … minutes; after three failures in a row it rests 5, 15, 45 minutes …, at most 6 h. A success ends the back-off, a resting indexer is skipped with the reason in the search trace, `/indexers/health` shows the rest and its error, and the rest survives a restart. A cardigann tracker that refuses one title alias is not asked the others (SKADI-T-0831).
- Fewer repeat searches. An upgrade or a season pack that finds nothing waits 6 h, 12 h, 24 h, then 72 h before the sweep searches it again; before, it was searched on every sweep. A season pack and an episode of the same season are not searched at the same time. A run holds its item until its workflow ends, not for at most an hour, so the sweep no longer starts a second run beside a long download; "another run for this acquirable is already in flight" is logged once per run (SKADI-T-0832).
- A search asks only the indexers that carry the media type. A cardigann tracker with a category map serves only the kinds in it (AudioBook Bay is no longer asked for TV or films); one with no map serves all. The search trace lists the indexers asked and those skipped, with the reason (SKADI-T-0830).
- Web: a library reached from inside the app (a click in the sidebar) keeps its filter in the address, so Back returns to it. It did so only when the library was opened by its address (SKADI-T-0821).
- Web: the film and book pages fit a phone. At phone width the text beside the poster was as wide as its longest line, so the synopsis and the file row were cut off at the right edge (SKADI-T-0814).

## [0.2.8] - 2026-12-21

### Added
- The Tailscale node has a fixed WireGuard port, published on the host, so devices at home connect to it directly instead of through a relay. A new install now publishes UDP 41642 on the host (not 41641, which the host's own Tailscale uses). `TAILSCALE_WG_PORT` changes the port; `TAILSCALE_WG_PUBLISH=false` turns it off; `angreal deploy up` stops before changing anything when the port is taken (SKADI-T-0810).

## [0.2.7] - 2026-12-21

### Added
- Skadi serves library posters itself. The first request for a poster fetches it once from the provider, stores a copy 342 px wide in `posters.cache_dir` (compose: a `posters` volume at `/data/posters`, capped by `posters.cache_max_mb`, default 1024, oldest out), and serves it with a one-year immutable cache. Lists add `poster_src`; the web tiles load it lazily, the service worker keeps it, and a poster that cannot be fetched falls back to the provider's URL (SKADI-T-0809).

### Changed
- The web app keeps the films, TV and audiobooks lists across navigation and shows them at once on return, then checks them with the server. `/movies`, `/series` and `/books` send an ETag per member and answer 304 when the list did not change. Sign-in and sign-out clear the kept lists (SKADI-T-0808).

## [0.2.6] - 2026-12-20

### Changed
- A season-pack import, by the hunter or by hand, places the pack's missing episodes and replaces an episode the library has only when the pack's copy ranks higher under the series' quality profile. Each other file is kept out with a reason, the preview shows the same, and a pack whose every episode is kept is not a failed import (SKADI-T-0805).
- The `downloads` table has indexes on `status` and on (`target_kind`, `target_ref`), so the worker's status reads and the per-item lookups no longer read the whole table. A new setting, `downloads.removed_retention_days` (default 0, off), deletes removed download rows older than that many days on the hunter's sweep (SKADI-T-0807).

## [0.2.5] - 2026-12-18

### Fixed
- The download worker read every download row, history included, about once a second for each download waiting for buffer room, so with a long history its loop stalled, its heartbeat went stale and leases lapsed. It now reads only the rows it can still act on, a waiting download checks for room every 10 seconds (`worker.room_check_secs`) sharing one read with the others, and "waiting for room" is logged when its reason changes and at most once a minute. Pause all and Resume all read only the rows they change (SKADI-T-0806).

## [0.2.4] - 2026-12-16

### Fixed
- A download that finished after its hunter run had ended was never imported: the next run did not take it up. The next run now re-attaches to a finished download that has no import yet and imports it, once; not one whose release is blocklisted, and not on an upgrade run. The worker's slot cap no longer puts a row that has just finished back in the queue (SKADI-T-0804).

## [0.2.3] - 2026-12-15

### Fixed
- The download worker failed to add a torrent with a file or folder name over 255 bytes ("File name too long"). Such a name is now cut to fit on disk, on a character boundary, keeping its extension and unique in its folder; names that fit are unchanged. The import and seeding use the cut names (SKADI-T-0803).

## [0.2.2] - 2026-12-13

### Added
- The compose file passes `PORT_FORWARD_ONLY` to gluetun (default off). With port forwarding on, set it so a reconnect only picks VPN servers that forward a port; the deploy README has a section on port forwarding with ProtonVPN (SKADI-T-0802).

## [0.2.1] - 2026-12-05

### Fixed
- A member, contributor or kid account got "not allowed" on the subtitles of an episode or film and on an episode's markers, so it had no subtitles and no skip intro or next episode. They are now allowed like the video, and a title the account's policy hides still answers not found (SKADI-T-0799).

## [0.2.0] - 2026-11-30

### Fixed
- A multi-file audiobook played only one part. An import of several audio parts now joins them into one M4B with a chapter per part, in part order: AAC parts are copied, MP3 parts encoded once. The parts move to a holding folder (`import.audiobook_parts_holding`, else the recycle bin) only once the M4B's length is within 1% of the parts'. A failed join changes nothing. `POST /audiobooks/join-parts` (admin; a dry run unless `apply=true`) joins the books already in the library, one at a time (SKADI-T-0796).
- An audiobook join works in the download buffer when one is set: ffmpeg writes the M4B and its length is checked there, then it is copied to the book's folder (temporary name, size check, rename) before the book points at it and the parts move. A join counts only against the buffer's free-space floor; below it, the join waits and is tried again later. Compose mounts the buffer into the server too, still off unless `SKADI_BUFFER_SOURCE` is set. Without a buffer the join works beside the book as before (SKADI-T-0797).

### Added
- A library check: an episode, film edition or audiobook edition whose file is gone from disk becomes Missing, with its file path, quality, score and media info cleared, and is unmonitored (`library.check.unmonitor_gone`; a film only when no edition of it has a file left). It runs at the end of each storage pass and on `POST /library/check/run` (admin only); `GET /library/check` shows the last runs and the changes. It changes nothing and says why when the library does not answer or more than `library.check.max_gone_percent` (10) of the files read are gone (SKADI-T-0792).
- The library check lists the media files in the library that no item holds, each with the episode, film edition or audiobook edition it matches by the library's naming, or why it matches none, and the path that naming would give it. An admin confirms one or all (`POST /library/check/orphans/confirm`); a confirmed file is imported where it is, with no copy, move or rename. Folders in `library.check.skip_folders` (default `audiobook/_review`) are skipped (SKADI-T-0793).
- Settings → Library details has a Library check section for the admin: the last run per kind and its result (or why it changed nothing), the items it set to Missing, the files waiting with their match and naming path, Confirm and Confirm all, Check now, and the unmonitor and skip-folder settings (SKADI-T-0794).
- A search for an item that still has a download in flight (queued, in a slot, paused, set aside or held for buffer room) grabs nothing new: the run re-attaches to that download and watches it to its end. A run that ended while its download waited (the monitor's 20-hour budget, a restart) no longer leads to a second download of the same item (SKADI-T-0795).
- The Downloads page shows each queued row's place in its own type's queue ("#2 TV"), and a set-aside row with its reason, how many times in a row and when it comes back; its Resume button brings it back now. A download stopped after its last set-aside has a "Gave up" badge and its reason. The settings show the buffer share of each type and where it is set (the worker's environment, here, or the default). The Android app does not know the new `set_aside` status yet (SKADI-T-0791).
- A download stopped for good after its last set-aside goes the way of a download the stall clock gives up on: the transfer and its data are dropped, the release is blocklisted and the item is searched again. Time in the queue or set aside does not count toward giving up; only the time in a slot does (SKADI-T-0790).
- A download with no progress is set aside: no metadata or no peers for 30 minutes since the claim, or no byte fetched for 2 hours once some data was. Its slot goes to the next download of its type at once; it comes back at the end of its type's queue after 1 hour, then 2, 4 and 8. A try that fetched data starts the count again; the 5th set-aside in a row stops it for good with the reason. The fetched data stays. New status `set_aside`; the timings are settings (`worker.set_aside_*`). A docs page covers the queue (SKADI-T-0789).
- A confirmed audiobook of several audio files on the Library check is queued to be joined into one M4B, as after a library import. A single-file book and a folder of one M4B beside other audio are not queued (SKADI-T-0798).

### Changed
- The download buffer has a share per media type in place of its single size cap: films 30 GB, TV 50 GB and audiobooks 20 GB by default (`worker.buffer_share_movie_gb`, `_tv_gb`, `_audiobook_gb`; Downloads settings, or `SKADI_WORKER_BUFFER_SHARE_*_GB` in the worker's environment). A new download is admitted only when it fits in its type's share, and only seeds of its type are evicted for it. The free-space floor stays one value. A download bigger than its share gets `buffer_too_small` with the share in the reason. The buffer log line reports use per type. `SKADI_WORKER_BUFFER_MAX_GB` is no longer read (SKADI-T-0788).
- Download slots per media type replace the single active-download cap: films 2, TV 4 and audiobooks 2 by default (`worker.slots_movie`, `worker.slots_tv`, `worker.slots_audiobook`). The worker claims each type on its own, priority then age, up to its slots; a type's free slots are not used by another type. The total is their sum. `worker.max_active` is gone, and its stored value is deleted at boot. A download with no media type waits in the film queue. Queue moves on the Downloads page stay within the row's type (SKADI-T-0787).

## [0.1.18] - 2026-11-28

### Added
- A download buffer for the download worker, off by default: with `SKADI_WORKER_BUFFER_DIR` set, new downloads download and seed in that folder and the worker's session state lives there; a finished download is copied to the complete folder on the library volume in one sequential write before it is reported complete. Downloads already on the library volume finish there (SKADI-T-0783).
- Limits for the download buffer: a size cap (`SKADI_WORKER_BUFFER_MAX_GB`, default 100) and a free-space floor (`SKADI_WORKER_BUFFER_MIN_FREE_GB`, default 20); the first one reached applies. A new download waits, still queued, until it fits; the oldest seeding copies are evicted to make room, and an evicted torrent stops seeding. At the seed limit the buffer copy is deleted; the library copy stays. The worker logs the buffer's use and limits. A download that can never fit gets the new status `buffer_too_small` with the reason: it is held like a pause, so its release is not blocklisted, the Downloads page shows the reason, and Resume tries it again (SKADI-T-0784).
- Deploy: `SKADI_BUFFER_SOURCE` in `.env` mounts a host folder as the worker's download buffer at `/buffer`, the worker only; empty keeps it off. `.env.example` has the source and the two limits; a docs page covers a local folder, an NFS share and a Kubernetes PVC; `angreal check compose` renders with and without a buffer (SKADI-T-0785).

### Fixed
- An import onto a file that was already in place (the same file, or a hard link of it) left a second name `<name>.skadi-incoming` beside it. Library details counted these as files with no item. Such an import now leaves the file as it is and reports it already present (SKADI-T-0781).
- An import that replaced an episode's or an edition's file deleted that file even when another episode or edition still pointed at it, such as a file of several episodes. That file is now kept, and the import preview no longer lists it as replaced (SKADI-T-0782).
- A manual import (`POST /downloads/import`) of a file already in place answered `imported: []`, and the Downloads page said "Nothing imported", although the item was recorded. The answer now lists such files under `already_present`, and the page says so (SKADI-T-0782).

## [0.1.17] - 2026-11-27

### Fixed
- The piece probe measured nothing when the first file in its queue was a large file in very many pieces: the count of such a file takes over a minute, the connection was closed after 60 seconds of silence, and the same file was tried again at every tick with no failure recorded. A count may now take 10 minutes; a file over that is left aside until the daemon starts again and the probe goes on with the next; counts that break five times in a row stop the probe with the reason, as the failure rule says; and a tick that has used its five minutes takes no new file (SKADI-T-0780).

## [0.1.16] - 2026-11-26

### Added
- A piece probe, off by default: Skadi can ask the storage host over SSH how many pieces each library file is in, which the mount cannot say. Set `storage.probe.host`, `.user` and `.path_map` in Settings → Library, store a private key or a password in Settings → Storage, then turn `storage.probe.pieces.enabled` on. It measures at most 120 files an hour, only reads, and needs `filefrag` or `python3` on the host. The host's key is kept at the first connection and a different key is refused. When the probe cannot work (login refused, key changed, no tool, wrong path map) it stops, a health check shows the reason, and it stays off until an admin clears it (SKADI-T-0775).
- Settings has a "Library details" page for the admin: files, size, space on disk, hard-linked files and gone files by kind; the free space of the library disk; when each kind was last read and whether a reading runs now; the list of every file, sorted and filtered by the daemon one page at a time; and the media files in the library folders that no item holds. Piece counts and checksums read "not measured" until their collectors exist (SKADI-T-0774).
- Skadi records the size, the space on disk, the hard links and the identity of each library file: when a file is imported, and in a pass over the library every 24 hours (`storage.sweep.interval_hours`; 0 turns it off). The pass also records the files that are gone and the media files in the library folders that no item holds. Nothing shows these yet; a "Library details" page follows (SKADI-T-0773).

### Fixed
- The VPN watchdog started a container that had been stopped on purpose: on a reconnect it restarted every container that shares the VPN's network, and a restart also starts a stopped one. It now restarts only those that were running, and names the ones it left stopped (SKADI-T-0771).
- The VPN watchdog did nothing while the VPN provider refused the login: gluetun kept retrying one server for 25 hours with the tunnel down and its container still reported healthy. The watchdog now also checks that traffic passes through the tunnel, and after three failed checks does its one clean reconnect, as it does for an unhealthy container (SKADI-T-0769).

## [0.1.15] - 2026-11-18

### Fixed
- Audiobook series packs often imported nothing for the book they were grabbed for. A file is now matched by its path below the download folder, a book titled after its series no longer ties with every file of the pack, and a pack of which the library tracks one book places that book and leaves the rest in the download. A pack that delivers other books and not the wanted one is marked failed for that book and not grabbed for it again (SKADI-T-0763).
- Audio that could not be matched was set aside in `_review` again on every repeat import, under `name.1`, `name.2` and so on, and only its last folder was kept, so discs of different books were mixed. A file already in `_review` is not linked again, and the path below the download folder is kept (SKADI-T-0763).
- The audiobook library-import scan read any ten-letter word in brackets as an ASIN, such as `(Unabridged)` (SKADI-T-0763).
- A download was given up on as "stalled at 0% for 3h", and its release blocklisted, while the download worker was stopped or still adding the torrent. A transfer whose worker has stopped renewing its claim is now reported as waiting for a worker, and a claimed transfer is not live until the worker says so; neither can stall (SKADI-T-0767).
- The download worker kept downloading a torrent after its job was removed, when the removal came while the torrent was still being added. The data stayed in the downloads folder with no job to import or delete it. The worker now drops such a torrent when it starts to track it, and every ten minutes drops any torrent in its session that has no live job. A removal that deletes data also removes the job's emptied folder (SKADI-T-0764).
- A manual import (Downloads → Import, `POST /downloads/import`) put the file in the library but left the film, episode or book Missing, so it was looked for again. The item now becomes Imported with the file's path and quality, as after an automatic import. A file that was already in place is counted too, so importing again repairs an item the old behaviour left Missing (SKADI-T-0766).
- An episode whose title starts with a number was read as a range of episodes: `S01E04 - 10.00 A.M.` matched episodes 4 to 10, so one file of a season pack was given to seven episodes. A second number is a range end only when it is tight against the dash (`E05-07`) or has its own marker (`E05 - E07`) (SKADI-T-0765).

## [0.1.14] - 2026-11-12

### Fixed
- A download waiting in the queue for a worker was given up on after 18 hours and its release blocklisted, without ever having been started. With `worker.max_active` set and many downloads queued, this blocklisted good releases and drove items down to worse ones. A download no worker has taken is now reported as waiting, and the give-up clock runs only from when a worker takes it (SKADI-T-0761).

## [0.1.13] - 2026-11-10

### Added
- Skadi for Samsung TV: a Tizen app in `clients/skadi-tizen` (COLLIERY-I-0673, SKADI-T-0758). Sign in once; Home with Continue watching, recently added and rows by genre; Movies and TV grids with a letter strip; search; a series page; a player that uses the TV's own decoder. It is installed in the TV's developer mode and is not part of the images.

### Fixed
- A Samsung TV could play a file but not skip through it. Its HTTP client reads response header names case-sensitively and did not see `accept-ranges` and `content-range`. HTTP/1.1 responses now carry Title-Case header names (SKADI-T-0756).
- The arm64 `skadi` image did not build. The web UI's lock file held wasm-bindgen 0.2.130, whose prebuilt arm64 tool needs a newer glibc than the image builder has. It is pinned to 0.2.129, the version 0.1.12 was built with (SKADI-T-0759).

### Changed
- Rust 1.95. `Cargo.lock` is committed, for the workspace and for the web and worker crates, so a new release of a dependency can no longer break CI on its own (SKADI-T-0757).

## [0.1.12] - 2026-10-25

### Added
- New imports, on the web and in the Android app (COLLIERY-I-0653). The web Overview has a New imports widget for every role: the latest 15, this week's count, and See all. `/new` lists every new import, newest first, with a media filter, an Upgrade pill and infinite scroll; a row opens its item, and an episode opens its season. Both views refresh every 30 s while the tab is visible (SKADI-T-0745). The Android app has a New tab with this week's count as its badge (SKADI-T-0746).
- `GET /new-imports?kind=&cursor=&limit=` and `GET /new-imports/count`: new imports filtered by the member's household policy, paged with a cursor, and the count of the last 7 days. Every role may read them (SKADI-T-0744).
- `acquisition_history.upgrade`: an import that replaced a file the library held is marked (SKADI-T-0743).

### Changed
- An `imported` history row now means a file new to the library. A resumed run that writes the same import again adds no second row. Library import of an upload (a file under `<library.root>/incoming`) writes a row; adopting an existing tree, and reconcile, write none (SKADI-T-0743).
- The web Overview's admin-only "Recently imported" feed is replaced by the New imports widget.
- The e2e harness registers the audiobooks library provider, as the daemon does.
- CI: a BDD runner that hangs gets its thread backtraces dumped and is killed after 3 minutes, instead of holding the job to its 40-minute timeout (SKADI-T-0747).

## [0.1.11] - 2026-10-18

### Fixed
- A kid lost an allowed audiobook when the book was deleted and added again: the list held the old book id. The list now matches a book by its id or its Audible ASIN, and a delete moves the entry to the ASIN (SKADI-T-0741).
- An audiobook download that holds the book as MP3s and as one M4B of the same length imports the M4B. It used to record the first MP3 (SKADI-T-0740).
- `angreal deploy up` and `redeploy` stop the downloader worker first and wait for it, so a slow worker stop no longer leaves the daemon down (SKADI-T-0645).

### Changed
- The M4B conversion uses an M4B already in the book's folder, when it is the same length as the other audio, instead of skipping the book. The edition moves onto it, seeding stops and the other audio is retired (SKADI-T-0139).
- CI builds and signs the Android APK, and the `skadi` image carries it, so the app update notice works without a separate publish (SKADI-T-0637).

## [0.1.10] - 2026-10-18

### Fixed
- The downloader worker grew about 29 MiB a minute until its memory cap. It now runs librqbit 9 from skadi's fork, which bounds the DHT peer-search queue (ikatson/rqbit#706) and the per-torrent peers map (ikatson/rqbit#667) (SKADI-T-0645).

### Changed
- The worker is on librqbit 9. It listens on one port (the forwarded port, else the first of the range), IPv4 only as before. The session saved by 0.1.9 restores without a full re-check.
- `angreal version bump` raises the Android app's version when the app changed since its version last rose, and bumps `aurora-css` and the e2e lockfile too.

### Added
- `import.audiobook_convert_concurrency` (default 3, 1 to 8): how many audiobooks convert to M4B at the same time. The AAC encoder uses its fast coder (SKADI-T-0139).

## [0.1.9] - 2026-10-17

### Fixed
- A multi-file audiobook reached the phone and the web player as its first part only. `/audio` now serves every MP3 part as one stream, `/chapters` lists the parts, the probed duration is the whole book, and a delete with files removes every part (SKADI-T-0738).

### Changed
- Web client on Aurora 0.6.1. Skadi's drawer, scroll lock, `<main>` id and `#main` height workarounds are gone; Skadi keeps its own skip link.
- Docs: plissken 0.2.0 (the release binary, pinned by sha256). Private items are out of the API reference; it has an overview page.
- Docs theme starlight-aurora v0.3.0.
- Docs: plissken 0.2.1 (was 0.2.0): intra-doc links resolve by the whole path (SKADI-T-0727).

### Added
- Import lists in the web UI: a Lists page under Settings creates, edits, syncs and deletes lists, and keeps exclusions; a movie or series page can exclude itself from every list (SKADI-T-0733).
- IMDb lists, fetched through FlareSolverr, and audiobook lists, added monitored by default (SKADI-T-0733).
- Android: films and episodes download for offline play, the way audiobooks do (SKADI-T-0637).
- A per-role sweep in the web e2e suite; `angreal version bump` and the release jobs stop when a page offers a role what the API refuses (SKADI-T-0639).
- List records carry sort keys (`sort_title`, `sort_name`, `sort_authors`, `sort_series`, `sort_collection`); the web and Android order by them (SKADI-T-0737).
- Optional conversion of a downloaded audiobook to one M4B with chapters (`import.audiobook_convert_to_m4b`, off by default). The image now has a small static `ffmpeg` for it. A converted book's download stops seeding and its MP3s are removed (SKADI-T-0139).
- Initial project structure
