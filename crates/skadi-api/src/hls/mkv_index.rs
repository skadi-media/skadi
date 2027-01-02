//! The keyframe index of a Matroska file (SKADI-T-0840).
//!
//! A Matroska file lists where its keyframes are in an element named Cues,
//! so a player can seek. This reads that list, and nothing else of the file:
//! the headers at the start, which say where the Cues are, and the Cues. No
//! tool we ship prints them: `ffprobe` uses them for its seeks only.
//!
//! The format is EBML: each element is an id, a length and a body, and a body
//! may hold elements. See RFC 9559 (Matroska) and RFC 8794 (EBML).
//!
//! Whatever is unexpected is an error, never a guess: the caller then finds
//! the keyframes by seeking.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

const EBML: u32 = 0x1A45_DFA3;
const SEGMENT: u32 = 0x1853_8067;
const SEEK_HEAD: u32 = 0x114D_9B74;
const SEEK: u32 = 0x4DBB;
const SEEK_ID: u32 = 0x53AB;
const SEEK_POSITION: u32 = 0x53AC;
const INFO: u32 = 0x1549_A966;
const TIMESTAMP_SCALE: u32 = 0x2A_D7B1;
const TRACKS: u32 = 0x1654_AE6B;
const TRACK_ENTRY: u32 = 0xAE;
const TRACK_NUMBER: u32 = 0xD7;
const TRACK_TYPE: u32 = 0x83;
const CLUSTER: u32 = 0x1F43_B675;
const CUES: u32 = 0x1C53_BB6B;
const CUE_POINT: u32 = 0xBB;
const CUE_TIME: u32 = 0xB3;
const CUE_TRACK_POSITIONS: u32 = 0xB7;
const CUE_TRACK: u32 = 0xF7;

const TYPE_VIDEO: u64 = 1;
/// The default TimestampScale: a tick is a millisecond.
const DEFAULT_SCALE: u64 = 1_000_000;
/// The largest element read into memory. The Cues of a long film are about
/// 1 MB; a larger length is a damaged file.
const MAX_BODY: u64 = 32 * 1024 * 1024;
/// Elements looked at before the first cluster. A file has about ten.
const MAX_HEADERS: usize = 1000;

/// The keyframe times of the first video track, in seconds, ascending.
///
/// # Errors
/// Why there is no index to use: not Matroska, no Cues, or a damaged file.
pub fn keyframes(file: &Path) -> Result<Vec<f64>, String> {
    let f = File::open(file).map_err(|e| format!("open: {e}"))?;
    read(f)
}

/// An element's id and where its body is. `end` is `None` for a length the
/// writer did not know (a live recording).
struct Element {
    id: u32,
    body: u64,
    end: Option<u64>,
}

fn read<R: Read + Seek>(mut r: R) -> Result<Vec<f64>, String> {
    let len = r.seek(SeekFrom::End(0)).map_err(|e| e.to_string())?;
    let head = element(&mut r, 0, len)?;
    if head.id != EBML {
        return Err("not a Matroska file".into());
    }
    let segment = element(&mut r, head.end.ok_or("damaged header")?, len)?;
    if segment.id != SEGMENT {
        return Err("no segment after the header".into());
    }
    let end = segment.end.unwrap_or(len);

    let mut scale = DEFAULT_SCALE;
    let mut track = None;
    let mut cues_at = None;
    let mut at = segment.body;
    for _ in 0..MAX_HEADERS {
        if at >= end {
            break;
        }
        let e = element(&mut r, at, end)?;
        match e.id {
            // The media starts: whatever comes later, the SeekHead names.
            CLUSTER => break,
            CUES => cues_at = Some(at),
            SEEK_HEAD if cues_at.is_none() => {
                cues_at =
                    seek_entry(&body(&mut r, &e)?, CUES)?.map(|p| p.saturating_add(segment.body));
            }
            INFO => {
                if let Some(s) = find_uint(&body(&mut r, &e)?, TIMESTAMP_SCALE)? {
                    scale = s;
                }
            }
            TRACKS => track = first_video_track(&body(&mut r, &e)?)?,
            _ => {}
        }
        at = e.end.ok_or("an element before the media has no length")?;
    }
    let track = track.ok_or("no video track")?;
    let cues = element(&mut r, cues_at.ok_or("the file has no Cues")?, end)?;
    if cues.id != CUES {
        return Err("the Cues are not where the file says".into());
    }

    let mut ticks = cue_times(&body(&mut r, &cues)?, track)?;
    ticks.sort_unstable();
    ticks.dedup();
    #[allow(clippy::cast_precision_loss)]
    Ok(ticks
        .into_iter()
        .map(|t| t as f64 * scale as f64 / 1e9)
        .collect())
}

/// The element at `at`, which must end by `limit`.
fn element<R: Read + Seek>(r: &mut R, at: u64, limit: u64) -> Result<Element, String> {
    if at >= limit {
        return Err("an element is past the end of the file".into());
    }
    // An id is at most 4 bytes and a length 8.
    let mut buf = Vec::with_capacity(12);
    r.seek(SeekFrom::Start(at)).map_err(|e| e.to_string())?;
    r.take(12)
        .read_to_end(&mut buf)
        .map_err(|e| e.to_string())?;
    let (id, size, used) = header(&buf)?;
    let body = at + used as u64;
    let end = match size {
        None => None,
        Some(n) => Some(
            body.checked_add(n)
                .filter(|e| *e <= limit)
                .ok_or("an element is longer than the file")?,
        ),
    };
    Ok(Element { id, body, end })
}

fn body<R: Read + Seek>(r: &mut R, e: &Element) -> Result<Vec<u8>, String> {
    let n = e.end.ok_or("an element has no length")? - e.body;
    if n > MAX_BODY {
        return Err(format!("an element of {n} bytes is too long"));
    }
    let mut buf = vec![0; usize::try_from(n).map_err(|e| e.to_string())?];
    r.seek(SeekFrom::Start(e.body)).map_err(|e| e.to_string())?;
    r.read_exact(&mut buf).map_err(|e| e.to_string())?;
    Ok(buf)
}

/// An element's id, its length (`None`: not known) and the bytes the two take.
fn header(b: &[u8]) -> Result<(u32, Option<u64>, usize), String> {
    let (id, n) = vint(b, 4, true)?;
    let (size, m) = vint(&b[n..], 8, false)?;
    let unknown = size == (1u64 << (7 * m)) - 1;
    let id = u32::try_from(id).map_err(|e| e.to_string())?;
    Ok((id, (!unknown).then_some(size), n + m))
}

/// An EBML number: the zero bits before the first one say how many bytes
/// follow. An id keeps that one bit (`marker`), a length does not.
fn vint(b: &[u8], max: usize, marker: bool) -> Result<(u64, usize), String> {
    let first = *b.first().ok_or("the element is cut short")?;
    let n = first.leading_zeros() as usize + 1;
    if n > max || b.len() < n {
        return Err("damaged element".into());
    }
    let mut v = u64::from(first);
    if !marker {
        v &= (1u64 << (8 - n)) - 1;
    }
    for x in &b[1..n] {
        v = v << 8 | u64::from(*x);
    }
    Ok((v, n))
}

/// The elements in a body: each id with its own body.
fn children(mut b: &[u8]) -> Result<Vec<(u32, &[u8])>, String> {
    let mut out = Vec::new();
    while !b.is_empty() {
        let (id, size, used) = header(b)?;
        let n =
            usize::try_from(size.ok_or("an element has no length")?).map_err(|e| e.to_string())?;
        let rest = &b[used..];
        if n > rest.len() {
            return Err("an element is longer than its parent".into());
        }
        out.push((id, &rest[..n]));
        b = &rest[n..];
    }
    Ok(out)
}

fn uint(b: &[u8]) -> Result<u64, String> {
    if b.len() > 8 {
        return Err("a number is too long".into());
    }
    Ok(b.iter().fold(0, |v, x| v << 8 | u64::from(*x)))
}

fn find_uint(b: &[u8], id: u32) -> Result<Option<u64>, String> {
    children(b)?
        .into_iter()
        .find(|(i, _)| *i == id)
        .map(|(_, v)| uint(v))
        .transpose()
}

/// Where a SeekHead says the element `id` is, from the segment's body on.
fn seek_entry(seek_head: &[u8], id: u32) -> Result<Option<u64>, String> {
    for (i, entry) in children(seek_head)? {
        if i == SEEK && find_uint(entry, SEEK_ID)? == Some(u64::from(id)) {
            return find_uint(entry, SEEK_POSITION);
        }
    }
    Ok(None)
}

fn first_video_track(tracks: &[u8]) -> Result<Option<u64>, String> {
    for (i, entry) in children(tracks)? {
        if i == TRACK_ENTRY && find_uint(entry, TRACK_TYPE)? == Some(TYPE_VIDEO) {
            return find_uint(entry, TRACK_NUMBER);
        }
    }
    Ok(None)
}

/// The times, in ticks, of the cue points that name `track`.
fn cue_times(cues: &[u8], track: u64) -> Result<Vec<u64>, String> {
    let mut out = Vec::new();
    for (i, point) in children(cues)? {
        if i != CUE_POINT {
            continue;
        }
        let mut time = None;
        let mut ours = false;
        for (i, v) in children(point)? {
            match i {
                CUE_TIME => time = Some(uint(v)?),
                CUE_TRACK_POSITIONS => ours |= find_uint(v, CUE_TRACK)? == Some(track),
                _ => {}
            }
        }
        if let (true, Some(t)) = (ours, time) {
            out.push(t);
        }
    }
    Ok(out)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use std::io::Cursor;

    fn el(id: u32, body: &[u8]) -> Vec<u8> {
        let mut out: Vec<u8> = id
            .to_be_bytes()
            .into_iter()
            .skip_while(|b| *b == 0)
            .collect();
        // Every length as 8 bytes: legal, and the offsets stay simple.
        out.extend((body.len() as u64 | 1 << 56).to_be_bytes());
        out.extend(body);
        out
    }

    fn num(id: u32, v: u64) -> Vec<u8> {
        el(id, &v.to_be_bytes())
    }

    fn track(number: u64, kind: u64) -> Vec<u8> {
        el(
            TRACK_ENTRY,
            &[num(TRACK_NUMBER, number), num(TRACK_TYPE, kind)].concat(),
        )
    }

    fn cue(ms: u64, track: u64) -> Vec<u8> {
        el(
            CUE_POINT,
            &[
                num(CUE_TIME, ms),
                el(CUE_TRACK_POSITIONS, &num(CUE_TRACK, track)),
            ]
            .concat(),
        )
    }

    /// A file with no media in it: an audio track 1, a video track 2, one
    /// cluster, and the Cues after it, where most files have them.
    pub fn mkv(cues: &[(u64, u64)]) -> Vec<u8> {
        let info = el(INFO, &num(TIMESTAMP_SCALE, DEFAULT_SCALE));
        let tracks = el(TRACKS, &[track(1, 2), track(2, 1)].concat());
        let cluster = el(CLUSTER, &[0xEC, 0x80]);
        let seek = |pos: u64| {
            let id = el(SEEK_ID, &CUES.to_be_bytes());
            el(
                SEEK_HEAD,
                &el(SEEK, &[id, num(SEEK_POSITION, pos)].concat()),
            )
        };
        let pos = [&seek(0), &info, &tracks, &cluster]
            .iter()
            .map(|p| p.len() as u64)
            .sum();
        let points: Vec<u8> = cues.iter().flat_map(|(t, n)| cue(*t, *n)).collect();
        let parts = [seek(pos), info, tracks, cluster, el(CUES, &points)].concat();
        [el(EBML, &[]), el(SEGMENT, &parts)].concat()
    }

    fn times(b: Vec<u8>) -> Result<Vec<f64>, String> {
        read(Cursor::new(b))
    }

    #[test]
    fn the_video_tracks_keyframes_are_read_in_order() {
        let b = mkv(&[(5, 2), (4005, 1), (8005, 2), (4170, 2), (8005, 2)]);
        assert_eq!(times(b).unwrap(), vec![0.005, 4.17, 8.005]);
    }

    #[test]
    fn a_file_with_no_index_or_another_format_says_so() {
        assert!(times(b"not really a film".to_vec()).is_err());
        assert!(times(Vec::new()).is_err());
        let tracks = el(TRACKS, &track(1, 1));
        let bare = [el(EBML, &[]), el(SEGMENT, &tracks)].concat();
        assert!(times(bare).unwrap_err().contains("no Cues"));
    }

    /// A damaged file ends in an error or an answer, and never in a panic or
    /// an endless loop: a zero byte where an id belongs did hang a first
    /// version of this reader.
    #[test]
    fn a_damaged_file_never_panics_or_hangs() {
        let good = mkv(&[(0, 2), (6000, 2)]);
        for i in 0..good.len() {
            assert!(times(good[..i].to_vec()).is_err(), "cut at {i}");
            for v in [0x00, 0x01, 0x7F, 0xFF] {
                let mut bad = good.clone();
                bad[i] = v;
                let _ = times(bad);
            }
        }
    }
}
