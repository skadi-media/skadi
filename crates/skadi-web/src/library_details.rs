//! Settings → Library details (SKADI-T-0774, design SKADI-D-0040): what the
//! library takes on disk.
//!
//! Three reads, each admin-only on the API side: the totals by kind with the
//! state of the storage sweeps (`/library/storage/summary`), the file list
//! (`/library/storage/files`, sorted, filtered and paged by the daemon) and
//! the files no item holds (`/library/storage/orphans`).
//!
//! The page shows what the mount gives: size, space on disk, hard links.
//! Piece counts and checksums read "not measured" until their collectors run.
//!
//! The library check (SKADI-T-0794, initiative COLLIERY-I-0693) has its own
//! section: when it last ran and what it did, the rows it set to Missing, the
//! files with no row waiting for a confirm, "Check now", and its settings.
//!
//! **The gate is a known-good role**, as on the System page: the panels and
//! their fetches live in a child that only an admin mounts (SKADI-T-0639).

use aurora_leptos::components::{
    Alert, Button, DetailList, KeyValue, PageRange, Pagination, Select, Switch, Table, TextInput,
    Textarea,
};
use aurora_leptos::tokens::token;
use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::api;
use crate::loading::{ListLoad, SkeletonKind};
use crate::movies::size_human;
use crate::system::{NO_VALUE, time_label};

/// Rows of one page of the file list and of the orphans.
pub const PAGE_SIZE: usize = 50;

/// What a piece count or a checksum shows before its collector has run.
pub const NOT_MEASURED: &str = "not measured";

/// The kind filter: `(value, label)`. The empty value is every kind.
pub const KIND_FILTERS: &[(&str, &str)] = &[
    ("", "All kinds"),
    ("movie", "Movies"),
    ("series", "TV"),
    ("audiobook", "Audiobooks"),
];

/// The state filter: `(value, label)`.
pub const STATE_FILTERS: &[(&str, &str)] = &[
    ("present", "On disk"),
    ("gone", "Gone"),
    ("all", "On disk and gone"),
];

/// The sort choices: `(value, label)`. Each sorts largest first, but the path
/// A to Z; the daemon picks that direction when none is sent.
pub const SORTS: &[(&str, &str)] = &[
    ("size", "Largest first"),
    ("disk", "Most space on disk"),
    ("links", "Most hard links"),
    ("mtime", "Newest file first"),
    ("path", "Path, A to Z"),
];

/// Whether this role may open the page: the admin only.
pub fn can_open(role: Option<&str>) -> bool {
    role == Some("admin")
}

/// The name of a kind as the page shows it. A kind this client does not know
/// is shown as the daemon sent it.
pub fn kind_label(kind: &str) -> String {
    KIND_FILTERS
        .iter()
        .find(|(v, _)| !v.is_empty() && *v == kind)
        .map_or_else(|| kind.to_string(), |(_, label)| (*label).to_string())
}

/// A byte count for a table cell. Zero is `0 B`, not a dash: an empty kind
/// has a size, and it is nothing.
pub fn bytes_label(bytes: i64) -> String {
    if bytes <= 0 {
        "0 B".into()
    } else {
        size_human(bytes as u64)
    }
}

/// How many of a kind's files a collector has measured: `not measured` while
/// it has done none, else `120 of 1,818`.
pub fn measured_label(measured: i64, files: i64) -> String {
    if measured <= 0 {
        NOT_MEASURED.into()
    } else {
        format!("{} of {}", count_label(measured), count_label(files))
    }
}

/// A count with thousands separators: `24,014`.
pub fn count_label(n: i64) -> String {
    let digits = n.unsigned_abs().to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    if n < 0 { format!("-{out}") } else { out }
}

/// Pieces per GB of the measured files, or `not measured`.
pub fn pieces_per_gb_label(pieces: i64, measured_bytes: i64) -> String {
    if measured_bytes <= 0 {
        NOT_MEASURED.into()
    } else {
        format!("{:.0}", pieces as f64 / (measured_bytes as f64 / 1e9))
    }
}

/// What a sweep is doing, in one line.
pub fn sweep_state(sweep: &api::StorageSweep) -> String {
    if sweep.running {
        "Running now".into()
    } else if let Some(why) = sweep.skipped.as_deref().filter(|w| !w.is_empty()) {
        format!("Last pass not completed: {why}")
    } else if sweep.finished_at.is_some() {
        "Idle".into()
    } else {
        "Waiting for its first pass".into()
    }
}

/// The query string of one page of the file list.
pub fn files_query(kind: &str, state: &str, sort: &str, offset: usize) -> String {
    let mut q = format!("state={state}&sort={sort}&limit={PAGE_SIZE}&offset={offset}");
    if !kind.is_empty() {
        q.push_str(&format!("&kind={kind}"));
    }
    q
}

/// The credential choices of the piece probe: `(value, label)`.
pub const CREDENTIAL_KINDS: &[(&str, &str)] = &[("key", "Private key"), ("password", "Password")];

/// The state of the piece probe in a few words.
pub fn probe_state_label(probe: &api::StorageProbe) -> String {
    match probe.state.as_str() {
        "off" => "Off".into(),
        "on" => "On".into(),
        "failed" => "Stopped after a failure".into(),
        "not_set_up" => format!("On, but not set up: {} missing", probe.missing.join(", ")),
        other => other.to_string(),
    }
}

/// A public key for a table cell: its type and the end of its body, enough to
/// compare with what the host prints.
pub fn host_key_label(key: Option<&str>) -> String {
    let Some(key) = key.map(str::trim).filter(|k| !k.is_empty()) else {
        return "none yet: it is kept at the first connection".into();
    };
    let mut parts = key.split_whitespace();
    match (parts.next(), parts.next()) {
        (Some(kind), Some(body)) if body.len() > 16 => {
            format!("{kind} …{}", &body[body.len() - 16..])
        }
        _ => key.to_string(),
    }
}

/// The result of one run of the library check, in plain words.
pub fn check_result_label(run: &api::CheckRun) -> String {
    if run.outcome == "done" {
        let set = match run.cleared {
            0 => "Nothing to change".to_string(),
            1 => "Set 1 item to Missing".to_string(),
            n => format!("Set {} items to Missing", count_label(n)),
        };
        let unread = if run.unreadable > 0 {
            format!(
                ", {} could not be read and were left alone",
                count_label(run.unreadable)
            )
        } else {
            String::new()
        };
        format!(
            "{set}. Read {} files, {} not found{unread}.",
            count_label(run.checked),
            count_label(run.gone)
        )
    } else {
        format!(
            "Changed nothing: {}",
            run.reason.as_deref().unwrap_or("no reason given")
        )
    }
}

/// Who started a run.
pub fn started_by_label(started_by: &str) -> &'static str {
    match started_by {
        "manual" => "Check now",
        _ => "After a reading",
    }
}

/// The answer of "Check now", in one line per kind.
pub fn check_now_summary(reports: &[api::CheckReport]) -> String {
    if reports.is_empty() {
        return "No library is being read yet: the check runs once the daemon's readings have started.".into();
    }
    reports
        .iter()
        .map(|r| {
            let what = if r.outcome == "done" {
                match r.changes.len() {
                    0 => "nothing to change".to_string(),
                    1 => "set 1 item to Missing".to_string(),
                    n => format!("set {n} items to Missing"),
                }
            } else {
                format!(
                    "changed nothing: {}",
                    r.reason.as_deref().unwrap_or("no reason given")
                )
            };
            format!("{}: {what}.", kind_label(&r.kind))
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The answer of a confirm, in one line.
pub fn confirm_summary(results: &[api::OrphanConfirmed]) -> String {
    let imported = results.iter().filter(|r| r.imported).count();
    let refused: Vec<String> = results
        .iter()
        .filter(|r| !r.imported)
        .map(|r| {
            format!(
                "{}: {}",
                r.path,
                r.reason.as_deref().unwrap_or("not imported")
            )
        })
        .collect();
    let head = match imported {
        0 => "Nothing imported.".to_string(),
        1 => "Imported 1 file where it is.".to_string(),
        n => format!("Imported {n} files where they are."),
    };
    if refused.is_empty() {
        head
    } else {
        format!("{head} Not imported: {}", refused.join("; "))
    }
}

/// How many findings "Confirm all" would import.
pub fn matched_count(findings: &[api::OrphanFinding]) -> usize {
    findings.iter().filter(|f| f.matched.is_some()).count()
}

/// A config value from the list, or its default.
pub fn config_value(keys: &[api::ConfigKey], key: &str) -> Option<String> {
    keys.iter()
        .find(|k| k.key == key)
        .map(|k| k.value.clone().unwrap_or_else(|| k.default.clone()))
}

fn pairs(options: &[(&str, &str)]) -> Vec<(String, String)> {
    options
        .iter()
        .map(|(v, label)| ((*v).to_string(), (*label).to_string()))
        .collect()
}

/// The Library details page. The admin gets the panels; any other known role
/// is told the page is not theirs; an unresolved role sees a loading line and
/// fetches nothing.
#[component]
pub fn LibraryDetailsPage() -> impl IntoView {
    let role = use_context::<crate::subnav::RoleCtx>().map(|r| r.0);
    move || {
        let role = role.and_then(|r| r.get());
        if can_open(role.as_deref()) {
            view! {
                <crate::subnav::SubNav/>
                <div class="page-head"><h2>"Library details"</h2></div>
                <LibraryDetailsPanels/>
            }
            .into_any()
        } else if role.is_none() {
            view! { <p class="muted">"Loading…"</p> }.into_any()
        } else {
            view! { <p class="muted">"This page is for the household admin."</p> }.into_any()
        }
    }
}

/// The panels and their fetches. Mounted for the admin only.
#[component]
fn LibraryDetailsPanels() -> impl IntoView {
    let summary = RwSignal::new(None::<api::StorageSummary>);
    let summary_load = ListLoad::new();
    let files = RwSignal::new(api::StorageFilesPage::default());
    let files_load = ListLoad::new();
    let orphans = RwSignal::new(api::StorageOrphansPage::default());
    let orphans_load = ListLoad::new();

    let kind = RwSignal::new(String::new());
    let state = RwSignal::new(String::from("present"));
    let sort = RwSignal::new(String::from("size"));
    let offset = RwSignal::new(0usize);
    let limit = RwSignal::new(PAGE_SIZE);
    let orphan_offset = RwSignal::new(0usize);

    let load_summary = move || {
        spawn_local(async move {
            if let Some(s) =
                summary_load.settle(api::library_storage_summary().await.map_err(|e| e.0))
            {
                let _ = summary.try_set(Some(s));
            }
        });
    };
    let load_files = move || {
        let query = files_query(
            &kind.get_untracked(),
            &state.get_untracked(),
            &sort.get_untracked(),
            offset.get_untracked(),
        );
        spawn_local(async move {
            if let Some(page) =
                files_load.settle(api::library_storage_files(&query).await.map_err(|e| e.0))
            {
                let _ = files.try_set(page);
            }
        });
    };
    let load_orphans = move || {
        let at = orphan_offset.get_untracked();
        spawn_local(async move {
            if let Some(page) = orphans_load.settle(
                api::library_storage_orphans(PAGE_SIZE, at)
                    .await
                    .map_err(|e| e.0),
            ) {
                let _ = orphans.try_set(page);
            }
        });
    };

    Effect::new(move |_| {
        load_summary();
        load_orphans();
    });
    // A new filter or sort starts at the first page; any of the four fetches
    // the list again. The daemon sorts and pages: the page never holds more
    // than one page of rows.
    Effect::new(move |prev: Option<(String, String, String)>| {
        let now = (kind.get(), state.get(), sort.get());
        if prev.as_ref().is_some_and(|p| *p != now) && offset.get_untracked() != 0 {
            // The offset effect below does the fetch.
            offset.set(0);
        } else {
            load_files();
        }
        now
    });
    Effect::new(move |prev: Option<usize>| {
        let at = offset.get();
        if prev.is_some_and(|p| p != at) {
            load_files();
        }
        at
    });

    view! {
        <section class="provider-section">
            <div class="section-head">
                <div>
                    <h3>"Totals"</h3>
                    <p class="muted">
                        "What each kind takes on disk, from the last reading of the library."
                    </p>
                </div>
            </div>
            {summary_load.status_n(SkeletonKind::Rows, Some(3), Callback::new(move |()| load_summary()))}
            {move || summary.get().map(|s| view! {
                <SpaceLine summary=s.clone()/>
                <KindTable kinds=s.kinds.clone() orphans=s.orphans.clone()/>
                <h3 class="storage-subhead">"Readings"</h3>
                <p class="muted">
                    "The daemon reads the size and the hard links of every file on a timer."
                </p>
                <SweepTable sweeps=s.sweeps.clone() kinds=s.kinds/>
            })}
        </section>

        <ProbePanel/>

        <LibraryCheckPanel/>

        <AudioTrackPanel/>

        <section class="provider-section">
            <div class="section-head">
                <div>
                    <h3>"Files"</h3>
                    <p class="muted">"Every file the library holds."</p>
                </div>
                <div class="page-head-actions">
                    <Select aria_label="Kind" value=kind option_pairs=pairs(KIND_FILTERS)/>
                    <Select aria_label="State" value=state option_pairs=pairs(STATE_FILTERS)/>
                    <Select aria_label="Sort" value=sort option_pairs=pairs(SORTS)/>
                </div>
            </div>
            {files_load.status(SkeletonKind::Rows, Callback::new(move |()| load_files()))}
            {move || files_load.is_loaded().then(|| view! {
                <FileTable files=files.with(|p| p.files.clone())/>
                <div class="checks">
                    <Pagination offset=offset limit=limit
                        total=Signal::derive(move || files.with(|p| p.total.max(0) as usize))
                        range_label=Callback::new(|r: PageRange| {
                            format!("{}–{} of {} files", r.first, r.last, r.total)
                        })
                        on_change=Callback::new(move |(off, _): (usize, usize)| offset.set(off))/>
                </div>
            })}
        </section>

        <section class="provider-section">
            <div class="section-head">
                <div>
                    <h3>"Files with no item"</h3>
                    <p class="muted">
                        "Media files in the library folders that no movie, episode or book holds. "
                        "Skadi lists them and changes none."
                    </p>
                </div>
            </div>
            {orphans_load.status(SkeletonKind::Rows, Callback::new(move |()| load_orphans()))}
            {move || orphans_load.is_loaded().then(|| view! {
                <OrphanTable orphans=orphans.with(|p| p.orphans.clone())/>
                <div class="checks">
                    <Pagination offset=orphan_offset limit=limit
                        total=Signal::derive(move || orphans.with(|p| p.total.max(0) as usize))
                        range_label=Callback::new(|r: PageRange| {
                            format!("{}–{} of {} files", r.first, r.last, r.total)
                        })
                        on_change=Callback::new(move |(off, _): (usize, usize)| {
                            orphan_offset.set(off);
                            load_orphans();
                        })/>
                </div>
            })}
        </section>
    }
}

/// Free space of the library's filesystem, when the daemon could read it.
#[component]
pub fn SpaceLine(summary: api::StorageSummary) -> impl IntoView {
    match (summary.free_bytes, summary.total_bytes) {
        (Some(free), Some(total)) if total > 0 => view! {
            <p class="storage-space">
                {format!("{} free of {} on the library disk.", size_human(free), size_human(total))}
            </p>
        }
        .into_any(),
        _ => view! {
            <p class="storage-space muted">"The free space of the library disk is not known."</p>
        }
        .into_any(),
    }
}

/// One row per kind, a total row, and the orphans.
#[component]
pub fn KindTable(kinds: Vec<api::StorageKind>, orphans: api::StorageOrphanTotals) -> impl IntoView {
    if kinds.is_empty() {
        return view! {
            <p class="muted">
                "No file has been read yet. The first reading starts a few minutes after the daemon starts."
            </p>
        }
        .into_any();
    }
    let sum = |f: fn(&api::StorageKind) -> i64| kinds.iter().map(f).sum::<i64>();
    let total = api::StorageKind {
        kind: "All".into(),
        files: sum(|k| k.files),
        size_bytes: sum(|k| k.size_bytes),
        disk_bytes: sum(|k| k.disk_bytes),
        linked: sum(|k| k.linked),
        measured: sum(|k| k.measured),
        measured_bytes: sum(|k| k.measured_bytes),
        pieces: sum(|k| k.pieces),
        checksummed: sum(|k| k.checksummed),
        gone: sum(|k| k.gone),
        last_read_at: None,
    };
    let row = |k: &api::StorageKind, class: &'static str| {
        view! {
            <tr class=class>
                <td data-label="Kind">{kind_label(&k.kind)}</td>
                <td class="nowrap num" data-label="Files">{count_label(k.files)}</td>
                <td class="nowrap num" data-label="Size">{bytes_label(k.size_bytes)}</td>
                <td class="nowrap num" data-label="On disk">{bytes_label(k.disk_bytes)}</td>
                <td class="nowrap num" data-label="Hard-linked">{count_label(k.linked)}</td>
                <td class="nowrap num" data-label="Gone">{count_label(k.gone)}</td>
                <td class="nowrap muted" data-label="Pieces per GB">
                    {pieces_per_gb_label(k.pieces, k.measured_bytes)}
                </td>
                <td class="nowrap muted" data-label="Checksums">
                    {measured_label(k.checksummed, k.files)}
                </td>
            </tr>
        }
    };
    let rows = kinds
        .iter()
        .map(|k| row(k, "storage-kind-row"))
        .collect_view();
    view! {
        <Table class:system-table=true class:storage-kinds=true>
            <thead>
                <tr>
                    <th>"Kind"</th>
                    <th>"Files"</th>
                    <th>"Size"</th>
                    <th>"On disk"</th>
                    <th>"Hard-linked"</th>
                    <th>"Gone"</th>
                    <th>"Pieces per GB"</th>
                    <th>"Checksums"</th>
                </tr>
            </thead>
            <tbody>
                {rows}
                {row(&total, "storage-kind-row storage-total-row")}
            </tbody>
        </Table>
        <p class="storage-orphans-line muted">
            {format!(
                "{} files with no item, {}.",
                count_label(orphans.files),
                bytes_label(orphans.size_bytes)
            )}
        </p>
    }
    .into_any()
}

/// The storage sweeps: what runs now, and when each kind was last read.
#[component]
pub fn SweepTable(sweeps: Vec<api::StorageSweep>, kinds: Vec<api::StorageKind>) -> impl IntoView {
    if sweeps.is_empty() {
        return view! { <p class="muted">"No reading has started since the daemon started."</p> }
            .into_any();
    }
    let rows = sweeps
        .into_iter()
        .map(|s| {
            // The time a kind was last read comes from the file rows, so it
            // is known after a restart, before the first pass of this run.
            let last_read = kinds
                .iter()
                .find(|k| k.kind == s.kind)
                .and_then(|k| k.last_read_at.clone());
            let found = s.last.as_ref().map_or_else(
                || NO_VALUE.to_string(),
                |r| {
                    format!(
                        "{} files, {} gone, {} with no item",
                        count_label(r.files as i64),
                        count_label(r.gone as i64),
                        count_label(r.orphans as i64)
                    )
                },
            );
            let class = if s.running {
                "sweep-row running"
            } else {
                "sweep-row"
            };
            view! {
                <tr class=class>
                    <td data-label="Kind">{kind_label(&s.kind)}</td>
                    <td class="sweep-state" data-label="State">{sweep_state(&s)}</td>
                    <td class="nowrap mono muted" data-label="Last read (UTC)">
                        {time_label(last_read.as_deref())}
                    </td>
                    <td class="muted" data-label="Last pass found">{found}</td>
                </tr>
            }
        })
        .collect_view();
    view! {
        <Table class:system-table=true class:storage-sweeps=true>
            <thead>
                <tr>
                    <th>"Kind"</th>
                    <th>"State"</th>
                    <th>"Last read (UTC)"</th>
                    <th>"Last pass found"</th>
                </tr>
            </thead>
            <tbody>{rows}</tbody>
        </Table>
    }
    .into_any()
}

/// One page of the file list.
#[component]
pub fn FileTable(files: Vec<api::StorageFile>) -> impl IntoView {
    if files.is_empty() {
        return view! { <p class="muted">"No files match."</p> }.into_any();
    }
    let rows = files
        .into_iter()
        .map(|f| {
            let pieces = match (f.pieces, f.pieces_at.as_deref()) {
                (Some(n), Some(_)) => count_label(n),
                _ => NOT_MEASURED.to_string(),
            };
            let checksum = if f.checksum_at.is_some() {
                "yes"
            } else {
                NOT_MEASURED
            };
            let class = if f.gone_at.is_some() {
                "storage-file-row gone"
            } else {
                "storage-file-row"
            };
            view! {
                <tr class=class>
                    <td class="storage-path mono" data-label="File">
                        {f.path.clone()}
                        {f.gone_at.as_ref().map(|at| view! {
                            <div class="muted storage-gone">
                                {format!("Not found since {} UTC", time_label(Some(at)))}
                            </div>
                        })}
                    </td>
                    <td class="nowrap" data-label="Kind">{kind_label(&f.kind)}</td>
                    <td class="nowrap num" data-label="Size">{bytes_label(f.size_bytes)}</td>
                    <td class="nowrap num" data-label="On disk">{bytes_label(f.disk_bytes)}</td>
                    <td class="nowrap num" data-label="Links">{count_label(f.links)}</td>
                    <td class="nowrap muted" data-label="Pieces">{pieces}</td>
                    <td class="nowrap muted" data-label="Checksum">{checksum}</td>
                    <td class="nowrap mono muted" data-label="Changed (UTC)">
                        {time_label(Some(&f.mtime))}
                    </td>
                </tr>
            }
        })
        .collect_view();
    view! {
        <Table class:system-table=true class:storage-files=true>
            <thead>
                <tr>
                    <th>"File"</th>
                    <th>"Kind"</th>
                    <th>"Size"</th>
                    <th>"On disk"</th>
                    <th>"Links"</th>
                    <th>"Pieces"</th>
                    <th>"Checksum"</th>
                    <th>"Changed (UTC)"</th>
                </tr>
            </thead>
            <tbody>{rows}</tbody>
        </Table>
    }
    .into_any()
}

/// One page of the files no item holds.
#[component]
pub fn OrphanTable(orphans: Vec<api::StorageOrphan>) -> impl IntoView {
    if orphans.is_empty() {
        return view! { <p class="muted">"Every media file in the library folders belongs to an item."</p> }
            .into_any();
    }
    let rows = orphans
        .into_iter()
        .map(|o| {
            view! {
                <tr class="storage-orphan-row">
                    <td class="storage-path mono" data-label="File">{o.path.clone()}</td>
                    <td class="nowrap num" data-label="Size">{bytes_label(o.size_bytes)}</td>
                    <td class="nowrap mono muted" data-label="Changed (UTC)">
                        {time_label(Some(&o.mtime))}
                    </td>
                    <td class="nowrap mono muted" data-label="First seen (UTC)">
                        {time_label(Some(&o.first_seen))}
                    </td>
                </tr>
            }
        })
        .collect_view();
    view! {
        <Table class:system-table=true class:storage-orphans=true>
            <thead>
                <tr>
                    <th>"File"</th>
                    <th>"Size"</th>
                    <th>"Changed (UTC)"</th>
                    <th>"First seen (UTC)"</th>
                </tr>
            </thead>
            <tbody>{rows}</tbody>
        </Table>
    }
    .into_any()
}

/// "12 films and 40 episodes" for the files that may need the track; `None`
/// when there is none.
pub fn audio_needs_label(needs: &[api::AudioTrackNeed]) -> Option<String> {
    let part = |kind: &str, one: &str, many: &str| {
        let n: i64 = needs
            .iter()
            .filter(|x| x.kind == kind)
            .map(|x| x.files)
            .sum();
        (n > 0).then(|| format!("{} {}", count_label(n), if n == 1 { one } else { many }))
    };
    let parts: Vec<String> = [
        part("movie", "film", "films"),
        part("series", "episode", "episodes"),
    ]
    .into_iter()
    .flatten()
    .collect();
    (!parts.is_empty()).then(|| parts.join(" and "))
}

/// The files that may need the track, all kinds together: how many, how big.
pub fn audio_needs_total(needs: &[api::AudioTrackNeed]) -> (i64, i64) {
    (
        needs.iter().map(|n| n.files).sum(),
        needs.iter().map(|n| n.bytes).sum(),
    )
}

/// The line under the heading: what may need the track.
pub fn audio_needs_line(o: &api::AudioTrackOverview) -> String {
    match audio_needs_label(&o.needs) {
        Some(label) => format!(
            "{label} may need it ({} together). Each one is read and written one time.",
            bytes_label(audio_needs_total(&o.needs).1)
        ),
        None => "No file in the library needs it now.".into(),
    }
}

/// How the queue stands: "3 wait, 10 done, 2 not needed, 1 failed". `None`
/// when no file was ever queued.
pub fn audio_queue_line(o: &api::AudioTrackOverview) -> Option<String> {
    let parts: Vec<String> = [
        (o.queued, "wait"),
        (o.done, "done"),
        (o.skipped, "not needed"),
        (o.failed, "failed"),
    ]
    .into_iter()
    .filter(|(n, _)| *n > 0)
    .map(|(n, word)| format!("{} {word}", count_label(n)))
    .collect();
    (!parts.is_empty()).then(|| parts.join(", "))
}

/// What a start of the pass says.
pub fn audio_run_note(run: api::AudioTrackRun) -> String {
    match run.queued {
        0 => "No file needs the track.".into(),
        1 => format!(
            "1 file queued ({}). It shows in Activity while it runs.",
            bytes_label(run.bytes)
        ),
        n => format!(
            "{} files queued ({}). They are changed one at a time, and show in Activity.",
            count_label(n),
            bytes_label(run.bytes)
        ),
    }
}

/// The playable sound track (SKADI-T-0836): what may need it in the library,
/// how the queue stands, start and stop of the pass, and the failures.
#[component]
fn AudioTrackPanel() -> impl IntoView {
    let overview = RwSignal::new(None::<api::AudioTrackOverview>);
    let load = ListLoad::new();
    let busy = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let note = RwSignal::new(None::<String>);

    let reload = move || {
        spawn_local(async move {
            if let Some(o) = load.settle(api::playable_audio().await.map_err(|e| e.0)) {
                let _ = overview.try_set(Some(o));
            }
        });
    };
    reload();
    let start = move |()| {
        busy.set(true);
        error.set(None);
        note.set(None);
        spawn_local(async move {
            match api::playable_audio_run(None, None).await {
                Ok(run) => {
                    let _ = note.try_set(Some(audio_run_note(run)));
                    reload();
                }
                Err(e) => {
                    let _ = error.try_set(Some(e.0));
                }
            }
            let _ = busy.try_set(false);
        });
    };
    let stop = move |()| {
        busy.set(true);
        error.set(None);
        note.set(None);
        spawn_local(async move {
            match api::playable_audio_stop().await {
                Ok(n) => {
                    let _ = note.try_set(Some(format!(
                        "Stopped. {} waiting {} taken off the queue; a file that is running ends its run.",
                        count_label(n),
                        if n == 1 { "file was" } else { "files were" }
                    )));
                    reload();
                }
                Err(e) => {
                    let _ = error.try_set(Some(e.0));
                }
            }
            let _ = busy.try_set(false);
        });
    };

    view! {
        <section class="provider-section audio-tracks">
            <div class="section-head">
                <div>
                    <h3>"Playable sound track"</h3>
                    <p class="muted">
                        "A film or an episode whose main sound track is DTS or TrueHD plays a "
                        "commentary on a phone and on many TVs. Skadi adds an AC3 copy of the main "
                        "track to such a file. New imports get it by themselves. The files already "
                        "in the library get it when you start it here."
                    </p>
                </div>
                <div class="page-head-actions">
                    <Button variant="default" disabled=busy on_click=Callback::new(move |()| reload())>
                        "Refresh"
                    </Button>
                </div>
            </div>
            {move || error.get().map(|e| view! {
                <Alert color=token::BAD class:check-error=true>{e}</Alert>
            })}
            {move || note.get().map(|n| view! { <p class="check-note">{n}</p> })}
            {load.status_n(SkeletonKind::Rows, Some(2), Callback::new(move |()| reload()))}
            {move || overview.get().map(|o| {
                let (files, _) = audio_needs_total(&o.needs);
                let queued = o.queued;
                let failures = o.failures.clone();
                view! {
                    {(!o.enabled).then(|| view! {
                        <Alert color=token::GOLD>
                            "The setting import.add_playable_audio is off: queued files wait until it is on."
                        </Alert>
                    })}
                    <p class="audio-needs">{audio_needs_line(&o)}</p>
                    {audio_queue_line(&o).map(|l| view! {
                        <p class="audio-queue">"So far: "{l}"."</p>
                    })}
                    <div class="checks">
                        {(files > 0).then(|| view! {
                            <Button variant="primary" loading=busy on_click=Callback::new(start)>
                                {format!("Add the track to {} {}", count_label(files),
                                    if files == 1 { "file" } else { "files" })}
                            </Button>
                        })}
                        {(queued > 0).then(|| view! {
                            <Button variant="default" loading=busy on_click=Callback::new(stop)>
                                "Stop"
                            </Button>
                        })}
                    </div>
                    {(!failures.is_empty()).then(|| view! {
                        <h3 class="storage-subhead">"Failed"</h3>
                        <p class="muted">
                            "These files are unchanged. A new start tries them again."
                        </p>
                        <ul class="audio-failures">
                            {failures.into_iter().map(|f| view! {
                                <li>
                                    <strong>{f.title.unwrap_or_else(|| "An item that is gone".into())}</strong>
                                    ": "{f.message}
                                </li>
                            }).collect_view()}
                        </ul>
                    })}
                }
            })}
        </section>
    }
}

/// "Add a playable sound track" for one film or one show (SKADI-T-0836), on
/// its Manage tab. Nothing for a role that may not start the pass.
#[component]
pub fn AddAudioTrackButton(kind: &'static str, parent: String) -> impl IntoView {
    let role = use_context::<crate::subnav::RoleCtx>().and_then(|r| r.0.get_untracked());
    let allowed = crate::surface::may_send(
        role.as_deref(),
        "POST",
        &format!("{}/library/audio-tracks/run", api::API_BASE),
    );
    let busy = RwSignal::new(false);
    let msg = RwSignal::new(String::new());
    allowed.then(|| {
        let on_click = move |()| {
            let parent = parent.clone();
            busy.set(true);
            spawn_local(async move {
                let said = match api::playable_audio_run(Some(kind), Some(&parent)).await {
                    Ok(run) => audio_run_note(run),
                    Err(e) => e.0,
                };
                let _ = msg.try_set(said);
                let _ = busy.try_set(false);
            });
        };
        view! {
            <Button variant="default" size="xs" loading=busy
                title="Adds an AC3 copy of a DTS or TrueHD main track, so phones and TVs play the film and not a commentary"
                on_click=Callback::new(on_click)>
                "Add a playable sound track"
            </Button>
            <span class="muted audio-track-said">{move || msg.get()}</span>
        }
    })
}

/// The library check (SKADI-T-0794): its last runs, the rows it set to
/// Missing, the files waiting for a confirm, "Check now" and its settings.
#[component]
fn LibraryCheckPanel() -> impl IntoView {
    let overview = RwSignal::new(None::<api::CheckOverview>);
    let overview_load = ListLoad::new();
    let findings = RwSignal::new(Vec::<api::OrphanFinding>::new());
    let findings_load = ListLoad::new();
    let busy = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let note = RwSignal::new(None::<String>);
    let unmonitor = RwSignal::new(true);
    let skip = RwSignal::new(String::new());
    let settings_loaded = RwSignal::new(false);

    let load_overview = move || {
        spawn_local(async move {
            if let Some(o) = overview_load.settle(api::library_check().await.map_err(|e| e.0)) {
                let _ = overview.try_set(Some(o));
            }
        });
    };
    let load_findings = move || {
        spawn_local(async move {
            if let Some(f) =
                findings_load.settle(api::library_check_orphans().await.map_err(|e| e.0))
            {
                let _ = findings.try_set(f);
            }
        });
    };
    let load_settings = move || {
        spawn_local(async move {
            if let Ok(keys) = api::list_config().await {
                if let Some(v) = config_value(&keys, api::CHECK_UNMONITOR_KEY) {
                    let _ = unmonitor.try_set(v.trim() != "false");
                }
                if let Some(v) = config_value(&keys, api::CHECK_SKIP_KEY) {
                    let _ = skip.try_set(v);
                }
                let _ = settings_loaded.try_set(true);
            }
        });
    };
    Effect::new(move |_| {
        load_overview();
        load_findings();
        load_settings();
    });

    let fail = move |e: api::ApiError| {
        let _ = error.try_set(Some(e.0));
        let _ = busy.try_set(false);
    };
    let check_now = move |()| {
        busy.set(true);
        error.set(None);
        note.set(None);
        spawn_local(async move {
            match api::library_check_run().await {
                Ok(reports) => {
                    let _ = note.try_set(Some(check_now_summary(&reports)));
                    let _ = busy.try_set(false);
                    load_overview();
                    load_findings();
                }
                Err(e) => fail(e),
            }
        });
    };
    let confirm = move |paths: Vec<String>, all: bool| {
        busy.set(true);
        error.set(None);
        note.set(None);
        spawn_local(async move {
            match api::library_check_confirm(&paths, all).await {
                Ok(results) => {
                    let _ = note.try_set(Some(confirm_summary(&results)));
                    let _ = busy.try_set(false);
                    load_findings();
                }
                Err(e) => fail(e),
            }
        });
    };
    let save = move |()| {
        busy.set(true);
        error.set(None);
        note.set(None);
        let (u, k) = (unmonitor.get_untracked(), skip.get_untracked());
        spawn_local(async move {
            let result = async {
                api::set_config(api::CHECK_UNMONITOR_KEY, if u { "true" } else { "false" }).await?;
                api::set_config(api::CHECK_SKIP_KEY, k.trim()).await
            }
            .await;
            match result {
                Ok(()) => {
                    let _ = note.try_set(Some("Settings saved.".into()));
                    let _ = busy.try_set(false);
                    load_findings();
                }
                Err(e) => fail(e),
            }
        });
    };

    view! {
        <section class="provider-section library-check">
            <div class="section-head">
                <div>
                    <h3>"Library check"</h3>
                    <p class="muted">
                        "Keeps the items in step with the files on disk. An item whose file is gone "
                        "is set to Missing. A file with no item is listed here, and imported where it "
                        "is when you confirm it. The check runs after each reading of the library."
                    </p>
                </div>
                <div class="page-head-actions">
                    <Button variant="primary" loading=busy on_click=Callback::new(check_now)>
                        "Check now"
                    </Button>
                </div>
            </div>
            {move || error.get().map(|e| view! {
                <Alert color=token::BAD class:check-error=true>{e}</Alert>
            })}
            {move || note.get().map(|n| view! { <p class="check-note">{n}</p> })}

            <h3 class="storage-subhead">"Last runs"</h3>
            {overview_load.status_n(SkeletonKind::Rows, Some(2), Callback::new(move |()| load_overview()))}
            {move || overview.get().map(|o| view! {
                <CheckRunTable runs=o.runs.clone()/>
                <h3 class="storage-subhead">"Set to Missing"</h3>
                <CheckChangeTable changes=o.changes.clone() total=o.total_changes/>
            })}

            <h3 class="storage-subhead">"Files waiting for a confirm"</h3>
            <p class="muted">
                "Each file is imported at the path where it is: nothing is copied, moved or renamed, "
                "even where the library's naming would put it elsewhere."
            </p>
            {findings_load.status(SkeletonKind::Rows, Callback::new(move |()| load_findings()))}
            {move || findings_load.is_loaded().then(|| {
                let list = findings.get();
                let matched = matched_count(&list);
                view! {
                    {(matched > 0).then(|| view! {
                        <div class="checks">
                            <Button variant="default" loading=busy
                                on_click=Callback::new(move |()| confirm(Vec::new(), true))>
                                {format!("Confirm all {matched} matched")}
                            </Button>
                        </div>
                    })}
                    <FindingTable findings=list
                        on_confirm=Callback::new(move |path: String| confirm(vec![path], false))
                        busy=busy/>
                }
            })}

            <h3 class="storage-subhead">"Settings"</h3>
            {move || settings_loaded.get().then(|| view! {
                <div class="check-settings">
                    <Switch checked=unmonitor
                        label="Unmonitor an item whose file is gone, so it is not searched again"/>
                    <div class="field">
                        <TextInput label="Folders to skip, under the library root, separated by commas"
                            value=skip placeholder="audiobook/_review"/>
                    </div>
                    <div class="checks">
                        <Button variant="default" loading=busy on_click=Callback::new(save)>
                            "Save the settings"
                        </Button>
                    </div>
                </div>
            })}
        </section>
    }
}

/// The newest run of each kind.
#[component]
pub fn CheckRunTable(runs: Vec<api::CheckRun>) -> impl IntoView {
    if runs.is_empty() {
        return view! { <p class="muted">"The check has not run yet."</p> }.into_any();
    }
    let rows = runs
        .into_iter()
        .map(|r| {
            let refused = r.outcome != "done";
            let result = check_result_label(&r);
            view! {
                <tr class="check-run-row" class:bad=refused>
                    <td data-label="Kind">{kind_label(&r.kind)}</td>
                    <td class="nowrap mono muted" data-label="Ran (UTC)">{time_label(Some(&r.finished_at))}</td>
                    <td class="nowrap" data-label="Started by">{started_by_label(&r.started_by)}</td>
                    <td class="check-result" data-label="Result">{result}</td>
                </tr>
            }
        })
        .collect_view();
    view! {
        <Table class:system-table=true class:check-runs=true>
            <thead>
                <tr>
                    <th>"Kind"</th>
                    <th>"Ran (UTC)"</th>
                    <th>"Started by"</th>
                    <th>"Result"</th>
                </tr>
            </thead>
            <tbody>{rows}</tbody>
        </Table>
    }
    .into_any()
}

/// The newest items the check set to Missing.
#[component]
pub fn CheckChangeTable(changes: Vec<api::CheckChange>, total: i64) -> impl IntoView {
    if changes.is_empty() {
        return view! { <p class="muted">"The check has set nothing to Missing."</p> }.into_any();
    }
    let shown = changes.len() as i64;
    let rows = changes
        .into_iter()
        .map(|c| {
            let unmonitored = if c.unmonitored { "yes" } else { "no" };
            view! {
                <tr class="check-change-row">
                    <td data-label="Item">{c.label.clone()}</td>
                    <td class="storage-path mono" data-label="Old file">{c.old_path.clone()}</td>
                    <td class="nowrap" data-label="Was">{c.old_status.clone()}</td>
                    <td class="nowrap" data-label="Unmonitored">{unmonitored}</td>
                    <td class="nowrap mono muted" data-label="When (UTC)">{time_label(c.at.as_deref())}</td>
                </tr>
            }
        })
        .collect_view();
    view! {
        <Table class:system-table=true class:check-changes=true>
            <thead>
                <tr>
                    <th>"Item"</th>
                    <th>"Old file"</th>
                    <th>"Was"</th>
                    <th>"Unmonitored"</th>
                    <th>"When (UTC)"</th>
                </tr>
            </thead>
            <tbody>{rows}</tbody>
        </Table>
        {(total > shown).then(|| view! {
            <p class="muted">{format!("The newest {} of {}.", count_label(shown), count_label(total))}</p>
        })}
    }
    .into_any()
}

/// The files with no row, each with its match and a confirm button.
#[component]
pub fn FindingTable(
    findings: Vec<api::OrphanFinding>,
    on_confirm: Callback<String>,
    busy: RwSignal<bool>,
) -> impl IntoView {
    if findings.is_empty() {
        return view! { <p class="muted">"No file is waiting."</p> }.into_any();
    }
    let rows = findings
        .into_iter()
        .map(|f| {
            let files = if f.files.len() > 1 {
                format!(" ({} files)", f.files.len())
            } else {
                String::new()
            };
            let path = f.path.clone();
            let matched = f.matched.clone();
            view! {
                <tr class="check-finding-row">
                    <td data-label="Kind">{kind_label(&f.kind)}</td>
                    <td class="storage-path mono" data-label="File">{format!("{}{files}", f.path)}</td>
                    {match matched {
                        Some(m) => {
                            let naming = if m.naming_differs {
                                format!("The naming would put it at {}", m.naming_path)
                            } else {
                                "Where the naming puts it".to_string()
                            };
                            view! {
                                <td data-label="Matches">
                                    <span class="check-match">{m.label.clone()}</span>
                                    {m.detail.clone().map(|d| view! { <span class="muted">{format!(" ({d})")}</span> })}
                                    <div class="muted check-naming" class:differs=m.naming_differs>{naming}</div>
                                </td>
                                <td data-label="">
                                    <Button variant="default" loading=busy
                                        on_click=Callback::new(move |()| on_confirm.run(path.clone()))>
                                        "Confirm"
                                    </Button>
                                </td>
                            }
                            .into_any()
                        }
                        None => view! {
                            <td data-label="Matches">
                                <span class="check-no-match">"No match"</span>
                                {f.why.clone().map(|w| view! { <div class="muted">{w}</div> })}
                            </td>
                            <td data-label=""></td>
                        }
                        .into_any(),
                    }}
                </tr>
            }
        })
        .collect_view();
    view! {
        <Table class:system-table=true class:check-findings=true>
            <thead>
                <tr>
                    <th>"Kind"</th>
                    <th>"File"</th>
                    <th>"Matches"</th>
                    <th></th>
                </tr>
            </thead>
            <tbody>{rows}</tbody>
        </Table>
    }
    .into_any()
}

/// The piece probe: its state, the Clear button after a failure, and the
/// credential it logs in with. The other settings are on Settings → Library,
/// under `storage`.
#[component]
fn ProbePanel() -> impl IntoView {
    let probe = RwSignal::new(None::<api::StorageProbe>);
    let load = ListLoad::new();
    let busy = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let kind = RwSignal::new(String::from("key"));
    let secret = RwSignal::new(String::new());
    let passphrase = RwSignal::new(String::new());

    let fetch = move || {
        spawn_local(async move {
            if let Some(p) = load.settle(api::storage_probe().await.map_err(|e| e.0)) {
                let _ = probe.try_set(Some(p));
            }
        });
    };
    Effect::new(move |_| fetch());

    // Every write answers with the probe's new state.
    let settle = move |result: Result<api::StorageProbe, api::ApiError>| {
        match result {
            Ok(p) => {
                let _ = probe.try_set(Some(p));
                let _ = error.try_set(None);
            }
            Err(e) => {
                let _ = error.try_set(Some(e.0));
            }
        }
        let _ = busy.try_set(false);
    };
    let clear = move |()| {
        busy.set(true);
        spawn_local(async move { settle(api::storage_probe_clear().await) });
    };
    let save = move |()| {
        let (k, s, p) = (
            kind.get_untracked(),
            secret.get_untracked(),
            passphrase.get_untracked(),
        );
        if s.trim().is_empty() {
            error.set(Some("Enter the password or the private key first.".into()));
            return;
        }
        busy.set(true);
        spawn_local(async move {
            let result = api::storage_probe_set_credential(&k, &s, &p).await;
            if result.is_ok() {
                // The secret leaves the page as soon as the daemon has it.
                let _ = secret.try_set(String::new());
                let _ = passphrase.try_set(String::new());
            }
            settle(result);
        });
    };
    let remove = move |()| {
        busy.set(true);
        spawn_local(async move { settle(api::storage_probe_delete_credential().await) });
    };

    view! {
        <section class="provider-section probe-panel">
            <div class="section-head">
                <div>
                    <h3>"Piece probe"</h3>
                    <p class="muted">
                        "Asks the storage host over SSH how many pieces each file is in. "
                        "It only reads. Its host, user, path map and rate are in Settings → Library, under storage."
                    </p>
                </div>
            </div>
            {load.status_n(SkeletonKind::Rows, Some(2), Callback::new(move |()| fetch()))}
            {move || error.get().map(|e| view! {
                <Alert color=token::BAD class:probe-error=true>{e}</Alert>
            })}
            {move || probe.get().map(|p| view! {
                <ProbeFacts probe=p.clone()/>
                {(p.state == "failed").then(|| view! {
                    <div class="checks">
                        <Button variant="default" loading=busy on_click=Callback::new(clear)>
                            "Clear the failure"
                        </Button>
                        <span class="muted">"Fix the cause first. The probe runs again after this."</span>
                    </div>
                })}
            })}
            {move || load.is_loaded().then(|| view! {
                <div class="probe-credential">
                    <div class="field">
                        <Select label="Logs in with" value=kind option_pairs=pairs(CREDENTIAL_KINDS)/>
                    </div>
                    {move || if kind.get() == "password" {
                        view! {
                            <div class="field">
                                <TextInput label="Password" input_type="password"
                                    autocomplete="off" value=secret/>
                            </div>
                        }
                        .into_any()
                    } else {
                        view! {
                            <div class="field">
                                <Textarea label="Private key" rows=5 mono=true value=secret
                                    placeholder="-----BEGIN OPENSSH PRIVATE KEY-----"/>
                            </div>
                            <div class="field">
                                <TextInput label="Passphrase of the key, if it has one"
                                    input_type="password" autocomplete="off" value=passphrase/>
                            </div>
                        }
                        .into_any()
                    }}
                    <div class="checks">
                        <Button variant="primary" loading=busy on_click=Callback::new(save)>
                            "Save the credential"
                        </Button>
                        {move || probe.get().and_then(|p| p.credential).map(|_| view! {
                            <Button variant="default" loading=busy on_click=Callback::new(remove)>
                                "Remove the stored credential"
                            </Button>
                        })}
                    </div>
                    <p class="muted">
                        "The credential is kept in the daemon's vault. This page never shows it again."
                    </p>
                </div>
            })}
        </section>
    }
}

/// What the daemon says of the piece probe. It carries no secret.
#[component]
pub fn ProbeFacts(probe: api::StorageProbe) -> impl IntoView {
    let failed = probe.state == "failed";
    let credential = match probe.credential.as_deref() {
        Some("key") => "a private key is stored",
        Some("password") => "a password is stored",
        Some(_) => "stored",
        None => "none stored",
    };
    let cleared = probe.cleared_at.as_ref().map(|at| {
        format!(
            "{} UTC by {}",
            time_label(Some(at)),
            probe
                .cleared_by
                .clone()
                .unwrap_or_else(|| "an admin".into())
        )
    });
    // After a clear the reason stays as a record; it is the last failure,
    // not a current one.
    let reason_label = if failed { "Reason" } else { "Last failure" };
    let state = probe_state_label(&probe);
    let host_key = host_key_label(probe.host_key.as_deref());
    view! {
        {failed.then(|| view! {
            <Alert color=token::BAD class:system-banner=true class:bad=true>
                "The piece probe has stopped. It does not try again until the failure is cleared."
            </Alert>
        })}
        <DetailList>
            <KeyValue label="State">
                <span class="probe-state">{state}</span>
            </KeyValue>
            {probe.reason.clone().map(|r| view! {
                <KeyValue label=reason_label>
                    <span class="probe-reason">{r}</span>
                    {probe.failed_at.as_ref().map(|at| view! {
                        <span class="muted">{format!(" ({} UTC)", time_label(Some(at)))}</span>
                    })}
                </KeyValue>
            })}
            {cleared.map(|c| view! { <KeyValue label="Cleared">{c}</KeyValue> })}
            <KeyValue label="Credential">{credential}</KeyValue>
            <KeyValue label="Host key">
                <span class="mono">{host_key}</span>
            </KeyValue>
        </DetailList>
    }
}
