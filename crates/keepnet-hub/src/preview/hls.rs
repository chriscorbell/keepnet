//! On-demand HLS (fMP4 segments) of transcoded video and audio.
//!
//! Safari and iOS won't play the progressive transcode of
//! [`video::transcode`] (no Range support), and a live transcode has no length
//! to seek in. This module serves the same conversion as an HLS VOD stream
//! whose segments are made when somebody asks for them:
//!
//! - The playlist ([`playlist_text`]) lists `ceil(duration / 6.4 s)` segments
//!   and is computed from ffprobe's duration alone.
//! - Segments come from *runs*: one ffmpeg process started at segment `k`
//!   (an input seek) encodes forward and writes one fragmented MP4 to its
//!   stdout. The [`Splitter`] cuts that stream into the init segment and one
//!   media segment per 6.4 s, rewrites the fragments' timestamps so they
//!   continue where the file really is (ffmpeg starts every run at 0), and
//!   the run stores them in the preview cache. Within a run the audio is
//!   continuous (a separate ffmpeg per segment would restart the AAC encoder
//!   at every boundary and put a tick in each).
//! - A run is throttled: it stops reading ffmpeg's output (so ffmpeg blocks
//!   on its pipe and uses no CPU) while it is more than [`AHEAD`] segments past
//!   the highest segment anybody asked for, which makes the next one or two
//!   segments ready before the player wants them. A seek that lands outside
//!   what the run is producing replaces the run.
//! - A run nobody asks anything of for [`RUN_IDLE`] is killed, and its
//!   transcode slot and source lease are freed.
//!
//! Segments and init segments are cached like every other preview (variants
//! [`Variant::HlsInit`] and [`Variant::HlsSegment`]), keyed by node, path, size,
//! mtime, profile and index, so a replayed or resumed video costs nothing and
//! works while the node is offline.

use super::cache::{CacheKey, CachedFile, Lookup, Variant};
use super::tools::Tools;
use super::video::{self, AttemptError};
use crate::error::{ApiErr, ApiResult};
use crate::state::Shared;
use bytes::Bytes;
use keepnet_proto::api::HwAccel;
use keepnet_proto::{ErrorCode, FileEntry};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use std::collections::{HashMap, VecDeque};
use std::ffi::OsString;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::AsyncReadExt;
use tokio::process::ChildStdout;
use tokio::sync::{OwnedSemaphorePermit, watch};
use tokio_util::sync::CancellationToken;

/// Length of one segment: exactly 300 AAC frames at 48 kHz, so segments cut
/// the audio on frame boundaries.
pub const SEGMENT_SECS: f64 = 6.4;
/// A run stays at most this many segments ahead of the highest segment that
/// was asked for.
pub const AHEAD: u32 = 2;
/// A run nobody has asked anything of for this long is killed.
pub const RUN_IDLE: Duration = Duration::from_secs(60);
/// A session that has had no request for this long and has no run is
/// forgotten.
const SESSION_FORGET: Duration = Duration::from_secs(10 * 60);
/// How long a request, in all, waits for its segment (the slot, the start of
/// ffmpeg and the segment itself) before giving up.
const REQUEST_WAIT: Duration = Duration::from_secs(90);
/// How long a run may take to write its first fragment. A first segment is
/// 6.4 s of media, which a software encoder on a busy machine needs a while
/// for (the progressive stream's limits are shorter: its first fragment is
/// much smaller).
const HW_FIRST_FRAGMENT: Duration = Duration::from_secs(20);
const SW_FIRST_FRAGMENT: Duration = Duration::from_secs(60);
/// Files longer than this aren't converted: a bogus duration would make a
/// huge playlist.
const MAX_DURATION_SECS: f64 = 48.0 * 3600.0;
/// A run is stopped to free its transcode slot for another stream when it is
/// parked (it has made everything the player asked for plus [`AHEAD`] more,
/// so the player has a buffer to play from) or when it has gone this long
/// without a request (or half the run idle time, if that is shorter). A
/// segment is 6.4 s of media, so a shorter limit would have two viewers take
/// each other's runs again and again.
const RELEASE_IDLE: Duration = Duration::from_secs(10);
/// How long a request waits for a transcode slot. Players don't handle a 429
/// for a segment well, so this is longer than the progressive stream's.
const SLOT_WAIT: Duration = Duration::from_secs(20);
/// A tail shorter than this isn't listed as a segment of its own when the
/// frame rate isn't known; with one it is `max(0.1, 2 / fps)` (see
/// [`tail_fold_secs`]). The last keyframe is forced at the last multiple of
/// 6.4 s, and a source that ends less than a frame or two after it (container
/// durations are rounded, and audio and video rarely end together) has no
/// frame there, so that segment could never be made.
const TAIL_FOLD_UNKNOWN_FPS: f64 = 0.5;
/// A fragment whose start is within this many seconds of a multiple of the
/// segment length starts that segment (encoders are a frame or two late).
const BOUNDARY_SLACK: f64 = 0.25;
/// Longest top-level box other than `mdat` the splitter buffers.
const MAX_BOX: u64 = 64 * 1024 * 1024;
/// Largest segment kept in memory while it is assembled.
const MAX_SEGMENT_BYTES: usize = 256 * 1024 * 1024;
/// How many finished segments a run keeps open for the requests waiting on
/// them, so a cache eviction right after the write can't lose one.
const RECENT_KEPT: usize = 4;
/// How long a run that has ended keeps those files open.
const RECENT_GRACE: Duration = Duration::from_secs(10);

// --- profiles ---------------------------------------------------------------

/// Which encoder (and so which init segment) a playlist uses. Segments of
/// different profiles never mix: the init segment names the codec.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HlsProfile {
    /// libx264.
    Software,
    /// h264_vaapi.
    Vaapi,
    /// h264_qsv.
    Qsv,
    /// A file with no real video stream: AAC in `audio/mp4`.
    Audio,
}

impl HlsProfile {
    /// The `p` query parameter.
    pub fn as_str(self) -> &'static str {
        match self {
            HlsProfile::Software => "sw",
            HlsProfile::Vaapi => "vaapi",
            HlsProfile::Qsv => "qsv",
            HlsProfile::Audio => "audio",
        }
    }

    pub fn parse(s: &str) -> Option<HlsProfile> {
        Some(match s {
            "sw" => HlsProfile::Software,
            "vaapi" => HlsProfile::Vaapi,
            "qsv" => HlsProfile::Qsv,
            "audio" => HlsProfile::Audio,
            _ => return None,
        })
    }

    /// The MIME type of its segments.
    pub fn mime(self) -> &'static str {
        match self {
            HlsProfile::Audio => "audio/mp4",
            _ => "video/mp4",
        }
    }

    /// The hardware encoder behind the profile, `HwAccel::None` for the rest.
    pub fn hw(self) -> HwAccel {
        match self {
            HlsProfile::Vaapi => HwAccel::Vaapi,
            HlsProfile::Qsv => HwAccel::Qsv,
            _ => HwAccel::None,
        }
    }
}

// --- the playlist -----------------------------------------------------------

/// How many segments a file of `duration_secs` has: `ceil(duration / 6.4)`,
/// at least one, and no trailing sliver shorter than a millisecond.
pub fn segment_count(duration_secs: f64) -> u32 {
    if !duration_secs.is_finite() || duration_secs <= 0.0 {
        return 1;
    }
    let n = (duration_secs / SEGMENT_SECS).ceil().max(1.0) as u32;
    if n > 1 && duration_secs - f64::from(n - 1) * SEGMENT_SECS < 0.001 {
        n - 1
    } else {
        n
    }
}

/// The longest tail past the last whole segment that isn't a segment of its
/// own: two frames (but at least a tenth of a second) when the source's frame
/// rate is known, else half a second.
pub fn tail_fold_secs(fps: Option<f64>) -> f64 {
    match fps {
        Some(f) if f.is_finite() && f > 0.0 => (2.0 / f).max(0.1),
        _ => TAIL_FOLD_UNKNOWN_FPS,
    }
}

/// The duration the playlist is made for: `duration_secs` without a tail
/// shorter than [`tail_fold_secs`] past the last whole segment.
pub fn playlist_duration(duration_secs: f64, fps: Option<f64>) -> f64 {
    let count = segment_count(duration_secs);
    if count > 1 && duration_secs - f64::from(count - 1) * SEGMENT_SECS < tail_fold_secs(fps) {
        f64::from(count - 1) * SEGMENT_SECS
    } else {
        duration_secs
    }
}

/// Seconds of segment `index` (of `count`) in a file of `duration_secs`.
fn segment_secs(index: u32, count: u32, duration_secs: f64) -> f64 {
    if index + 1 < count {
        SEGMENT_SECS
    } else {
        (duration_secs - f64::from(count - 1) * SEGMENT_SECS).max(0.0)
    }
}

/// Everything except RFC 3986 unreserved characters is escaped.
const NAME_SET: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

/// A file name as one relative URI segment.
pub fn encode_name(name: &str) -> String {
    utf8_percent_encode(name, NAME_SET).to_string()
}

/// The media playlist of a file. `name_encoded` is [`encode_name`] of the file
/// name (the segment URIs are relative to the playlist's own URL, so they
/// reach the same route), `version` is `<size>-<mtime_ms>`.
pub fn playlist_text(
    name_encoded: &str,
    version: &str,
    profile: HlsProfile,
    duration_secs: f64,
) -> String {
    let count = segment_count(duration_secs);
    let uri = |part: &str| {
        format!(
            "./{name_encoded}?v={version}&p={}&part={part}",
            profile.as_str()
        )
    };
    let lengths: Vec<f64> = (0..count)
        .map(|i| segment_secs(i, count, duration_secs))
        .collect();
    let longest = lengths.iter().copied().fold(0.0, f64::max);
    let target = (longest.ceil() as u64).max(7);
    let mut out = String::with_capacity(256 + count as usize * (name_encoded.len() + 64));
    out.push_str("#EXTM3U\n#EXT-X-VERSION:7\n");
    out.push_str(&format!("#EXT-X-TARGETDURATION:{target}\n"));
    out.push_str(
        "#EXT-X-PLAYLIST-TYPE:VOD\n#EXT-X-MEDIA-SEQUENCE:0\n#EXT-X-INDEPENDENT-SEGMENTS\n",
    );
    out.push_str(&format!("#EXT-X-MAP:URI=\"{}\"\n", uri("init")));
    for (i, secs) in lengths.iter().enumerate() {
        out.push_str(&format!("#EXTINF:{secs:.3},\n{}\n", uri(&i.to_string())));
    }
    out.push_str("#EXT-X-ENDLIST\n");
    out
}

// --- cutting ffmpeg's fragmented MP4 into segments ------------------------------

/// A problem in the fragmented MP4 ffmpeg wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SplitError(String);

impl SplitError {
    fn new(why: impl Into<String>) -> SplitError {
        SplitError(why.into())
    }
}

impl std::fmt::Display for SplitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

type SplitResult<T> = Result<T, SplitError>;

/// What the splitter finds in ffmpeg's output.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// `ftyp` + `moov`: the init segment.
    Init(Vec<u8>),
    /// A `moof` (timestamps and sequence number already rewritten) that
    /// belongs to segment `index`. The `mdat` follows as [`Event::Mdat`].
    Fragment { index: u32, moof: Vec<u8> },
    /// A piece of the `mdat` of the last fragment (the first piece starts
    /// with the box header).
    Mdat(Vec<u8>),
}

/// Which segment a fragment starting at `t` seconds belongs to: the nearest
/// boundary if `t` is within a quarter second of one (an encoder may emit
/// its keyframe a frame late), else the segment `t` falls in. Never earlier
/// than `current`, the segment the stream is already in.
pub fn assign_index(t: f64, current: Option<u32>) -> u32 {
    let t = t.max(0.0);
    let nearest = (t / SEGMENT_SECS).round();
    let index = if (t - nearest * SEGMENT_SECS).abs() <= BOUNDARY_SLACK {
        nearest
    } else {
        (t / SEGMENT_SECS).floor()
    } as u32;
    current.map_or(index, |c| index.max(c))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    Ftyp,
    Moov,
    Fragments,
}

/// A track from the `moov`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TrackInfo {
    id: u32,
    timescale: u32,
    handler: [u8; 4],
}

/// Splits the fragmented MP4 a run writes into [`Event`]s, rewriting what
/// has to change so the pieces of different runs fit together:
///
/// - every `tfdt` (base media decode time) gets `k * 6.4 s` added, in its
///   track's timescale, because ffmpeg's timestamps start at 0 for every run
///   (`k` is the segment the run started at);
/// - every `mfhd` sequence number becomes `segment * 1000 + n + 1` (`n` counts
///   the fragments of the segment), so they increase across runs.
///
/// `trun` data offsets are relative to the `moof` (`default_base_moof`), so
/// the fragments are otherwise copied as they are. Boxes other than `ftyp`,
/// `moov`, `moof` and `mdat` are dropped.
pub struct Splitter {
    buf: Vec<u8>,
    /// Bytes of the current `mdat` still to pass through.
    mdat_left: u64,
    awaiting_mdat: bool,
    stage: Stage,
    ftyp: Option<Vec<u8>>,
    tracks: Vec<TrackInfo>,
    /// The track whose timestamps place a fragment: video, else the first.
    clock_track: Option<u32>,
    offset_secs: f64,
    current: Option<u32>,
    fragments_in_segment: u32,
}

impl Splitter {
    /// For a run that started at segment `start`.
    pub fn new(start: u32) -> Splitter {
        Splitter {
            buf: Vec::new(),
            mdat_left: 0,
            awaiting_mdat: false,
            stage: Stage::Ftyp,
            ftyp: None,
            tracks: Vec::new(),
            clock_track: None,
            offset_secs: f64::from(start) * SEGMENT_SECS,
            current: None,
            fragments_in_segment: 0,
        }
    }

    /// Feeds the next bytes of the stream (any size) and returns what they
    /// completed.
    pub fn push(&mut self, data: &[u8]) -> SplitResult<Vec<Event>> {
        self.buf.extend_from_slice(data);
        let mut events = Vec::new();
        let mut pos = 0usize;
        loop {
            let avail = self.buf.len() - pos;
            if self.mdat_left > 0 {
                if avail == 0 {
                    break;
                }
                let take = self.mdat_left.min(avail as u64) as usize;
                events.push(Event::Mdat(self.buf[pos..pos + take].to_vec()));
                pos += take;
                self.mdat_left -= take as u64;
                continue;
            }
            let rest = &self.buf[pos..];
            let Some(header) = read_header(rest)? else {
                break;
            };
            if &header.typ == b"mdat" {
                if !self.awaiting_mdat {
                    return Err(SplitError::new("a media data box without a fragment"));
                }
                let take = header.size.min(rest.len() as u64) as usize;
                events.push(Event::Mdat(rest[..take].to_vec()));
                self.mdat_left = header.size - take as u64;
                self.awaiting_mdat = false;
                pos += take;
                continue;
            }
            if header.size > MAX_BOX {
                return Err(SplitError::new("a box is too large"));
            }
            if (rest.len() as u64) < header.size {
                break;
            }
            let whole = rest[..header.size as usize].to_vec();
            pos += header.size as usize;
            if let Some(event) = self.on_box(header.typ, whole)? {
                events.push(event);
            }
        }
        self.buf.drain(..pos);
        Ok(events)
    }

    /// Call at the end of the stream: it must not stop in the middle of a box.
    pub fn finish(&self) -> SplitResult<()> {
        if self.mdat_left > 0 || !self.buf.is_empty() {
            return Err(SplitError::new("the stream ends in the middle of a box"));
        }
        if self.stage != Stage::Fragments {
            return Err(SplitError::new("the stream has no header"));
        }
        Ok(())
    }

    fn on_box(&mut self, typ: [u8; 4], whole: Vec<u8>) -> SplitResult<Option<Event>> {
        match (&typ, self.stage) {
            (b"ftyp", Stage::Ftyp) => {
                self.ftyp = Some(whole);
                self.stage = Stage::Moov;
                Ok(None)
            }
            (b"moov", Stage::Ftyp | Stage::Moov) => {
                self.tracks = parse_moov(&whole)?;
                self.clock_track = self
                    .tracks
                    .iter()
                    .find(|t| &t.handler == b"vide")
                    .or(self.tracks.first())
                    .map(|t| t.id);
                let mut init = self.ftyp.take().unwrap_or_default();
                init.extend_from_slice(&whole);
                self.stage = Stage::Fragments;
                Ok(Some(Event::Init(init)))
            }
            (b"moof", Stage::Fragments) => self.on_moof(whole).map(Some),
            (b"moof", _) => Err(SplitError::new("a fragment before the header")),
            _ => Ok(None),
        }
    }

    fn on_moof(&mut self, mut moof: Vec<u8>) -> SplitResult<Event> {
        let plan = plan_moof(&moof)?;
        let mut clock_t = None;
        let mut any_t = None;
        for t in &plan.tfdts {
            let timescale = self
                .tracks
                .iter()
                .find(|x| x.id == t.track)
                .map(|x| x.timescale)
                .filter(|ts| *ts > 0)
                .ok_or_else(|| SplitError::new("a fragment of an unknown track"))?;
            let add = (self.offset_secs * f64::from(timescale)).round() as u64;
            let time = t
                .read(&moof)?
                .checked_add(add)
                .ok_or_else(|| SplitError::new("a timestamp overflows"))?;
            t.write(&mut moof, time)?;
            let secs = time as f64 / f64::from(timescale);
            if Some(t.track) == self.clock_track {
                clock_t = Some(secs);
            }
            any_t.get_or_insert(secs);
        }
        let t = clock_t
            .or(any_t)
            .ok_or_else(|| SplitError::new("a fragment without timestamps"))?;
        let index = assign_index(t, self.current);
        if self.current == Some(index) {
            self.fragments_in_segment += 1;
        } else {
            self.current = Some(index);
            self.fragments_in_segment = 0;
        }
        let seq = index
            .saturating_mul(1000)
            .saturating_add(self.fragments_in_segment.min(999) + 1);
        put_u32(&mut moof, plan.mfhd_sequence, seq)?;
        self.awaiting_mdat = true;
        Ok(Event::Fragment { index, moof })
    }
}

/// A box header: total size (header included), header length, type.
struct BoxHeader {
    size: u64,
    len: usize,
    typ: [u8; 4],
}

/// Reads the header at the start of `buf`; `None` while more bytes are needed.
fn read_header(buf: &[u8]) -> SplitResult<Option<BoxHeader>> {
    if buf.len() < 8 {
        return Ok(None);
    }
    let size32 = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]);
    let typ = [buf[4], buf[5], buf[6], buf[7]];
    let (size, len) = match size32 {
        // A 64-bit size follows the type.
        1 => {
            if buf.len() < 16 {
                return Ok(None);
            }
            let big = u64::from_be_bytes(buf[8..16].try_into().expect("8 bytes"));
            (big, 16)
        }
        0 => return Err(SplitError::new("a box that runs to the end of the stream")),
        n => (u64::from(n), 8),
    };
    if size < len as u64 {
        return Err(SplitError::new("a box smaller than its header"));
    }
    Ok(Some(BoxHeader { size, len, typ }))
}

/// A box inside a buffer: where its payload starts and where it ends.
#[derive(Clone, Copy)]
struct Child {
    typ: [u8; 4],
    payload: usize,
    end: usize,
}

/// The boxes laid end to end in `buf[from..to]`.
fn children(buf: &[u8], from: usize, to: usize) -> SplitResult<Vec<Child>> {
    let mut out = Vec::new();
    let mut pos = from;
    while pos < to {
        let header = read_header(&buf[pos..to])?
            .ok_or_else(|| SplitError::new("a box cut short inside its parent"))?;
        let end = usize::try_from(header.size)
            .ok()
            .and_then(|s| pos.checked_add(s))
            .filter(|e| *e <= to)
            .ok_or_else(|| SplitError::new("a box larger than its parent"))?;
        out.push(Child {
            typ: header.typ,
            payload: pos + header.len,
            end,
        });
        pos = end;
    }
    Ok(out)
}

fn get_u32(buf: &[u8], pos: usize) -> SplitResult<u32> {
    buf.get(pos..pos + 4)
        .map(|b| u32::from_be_bytes(b.try_into().expect("4 bytes")))
        .ok_or_else(|| SplitError::new("a box too short"))
}

fn get_u64(buf: &[u8], pos: usize) -> SplitResult<u64> {
    buf.get(pos..pos + 8)
        .map(|b| u64::from_be_bytes(b.try_into().expect("8 bytes")))
        .ok_or_else(|| SplitError::new("a box too short"))
}

fn put_u32(buf: &mut [u8], pos: usize, v: u32) -> SplitResult<()> {
    buf.get_mut(pos..pos + 4)
        .map(|b| b.copy_from_slice(&v.to_be_bytes()))
        .ok_or_else(|| SplitError::new("a box too short"))
}

fn find(list: &[Child], typ: &[u8; 4]) -> Option<Child> {
    list.iter().find(|c| &c.typ == typ).copied()
}

/// The tracks of a `moov` box (header included): id, timescale, handler.
fn parse_moov(moov: &[u8]) -> SplitResult<Vec<TrackInfo>> {
    let top = children(moov, 0, moov.len())?;
    let moov_box = find(&top, b"moov").ok_or_else(|| SplitError::new("no moov box"))?;
    let mut tracks = Vec::new();
    for trak in children(moov, moov_box.payload, moov_box.end)? {
        if &trak.typ != b"trak" {
            continue;
        }
        let parts = children(moov, trak.payload, trak.end)?;
        let (Some(tkhd), Some(mdia)) = (find(&parts, b"tkhd"), find(&parts, b"mdia")) else {
            continue;
        };
        let version = *moov
            .get(tkhd.payload)
            .ok_or_else(|| SplitError::new("a box too short"))?;
        let id = get_u32(moov, tkhd.payload + if version == 1 { 20 } else { 12 })?;
        let media = children(moov, mdia.payload, mdia.end)?;
        let mdhd = find(&media, b"mdhd").ok_or_else(|| SplitError::new("a track without mdhd"))?;
        let version = *moov
            .get(mdhd.payload)
            .ok_or_else(|| SplitError::new("a box too short"))?;
        let timescale = get_u32(moov, mdhd.payload + if version == 1 { 20 } else { 12 })?;
        let handler = match find(&media, b"hdlr") {
            Some(h) => get_u32(moov, h.payload + 8)?.to_be_bytes(),
            None => [0; 4],
        };
        tracks.push(TrackInfo {
            id,
            timescale,
            handler,
        });
    }
    if tracks.is_empty() {
        return Err(SplitError::new("the header has no tracks"));
    }
    Ok(tracks)
}

/// Where a `tfdt` value sits in a `moof`.
struct Tfdt {
    track: u32,
    pos: usize,
    version: u8,
}

impl Tfdt {
    fn read(&self, moof: &[u8]) -> SplitResult<u64> {
        if self.version == 1 {
            get_u64(moof, self.pos)
        } else {
            get_u32(moof, self.pos).map(u64::from)
        }
    }

    fn write(&self, moof: &mut [u8], value: u64) -> SplitResult<()> {
        if self.version == 1 {
            moof.get_mut(self.pos..self.pos + 8)
                .map(|b| b.copy_from_slice(&value.to_be_bytes()))
                .ok_or_else(|| SplitError::new("a box too short"))
        } else {
            let v = u32::try_from(value)
                .map_err(|_| SplitError::new("a timestamp doesn't fit a version 0 tfdt"))?;
            put_u32(moof, self.pos, v)
        }
    }
}

/// What to rewrite in a `moof`.
struct MoofPlan {
    /// Position of the `mfhd` sequence number.
    mfhd_sequence: usize,
    tfdts: Vec<Tfdt>,
}

fn plan_moof(moof: &[u8]) -> SplitResult<MoofPlan> {
    let top = children(moof, 0, moof.len())?;
    let moof_box = find(&top, b"moof").ok_or_else(|| SplitError::new("no moof box"))?;
    let mut mfhd_sequence = None;
    let mut tfdts = Vec::new();
    for child in children(moof, moof_box.payload, moof_box.end)? {
        match &child.typ {
            b"mfhd" => mfhd_sequence = Some(child.payload + 4),
            b"traf" => {
                let parts = children(moof, child.payload, child.end)?;
                // A track fragment without a timestamp couldn't be placed in
                // the file's timeline: that is a broken stream, not a skip.
                let (Some(tfhd), Some(tfdt)) = (find(&parts, b"tfhd"), find(&parts, b"tfdt"))
                else {
                    return Err(SplitError::new("a track fragment without tfhd or tfdt"));
                };
                tfdts.push(Tfdt {
                    track: get_u32(moof, tfhd.payload + 4)?,
                    pos: tfdt.payload + 4,
                    version: *moof
                        .get(tfdt.payload)
                        .ok_or_else(|| SplitError::new("a box too short"))?,
                });
            }
            _ => {}
        }
    }
    Ok(MoofPlan {
        mfhd_sequence: mfhd_sequence.ok_or_else(|| SplitError::new("a fragment without mfhd"))?,
        tfdts,
    })
}

// --- what ffmpeg is asked to do --------------------------------------------------

/// Refuses a duration no real file has: a bogus one (a broken header) would
/// make a playlist of millions of segments.
fn check_length(duration_secs: f64) -> ApiResult<()> {
    if duration_secs > MAX_DURATION_SECS {
        return Err(ApiErr::new(
            ErrorCode::Unsupported,
            "this file is longer than 48 hours, which Keepnet doesn't convert for this browser",
        ));
    }
    Ok(())
}

/// What ffprobe found out about a file, as far as HLS cares.
#[derive(Debug, Clone)]
pub struct Plan {
    /// The length the playlist is made for ([`playlist_duration`] of what
    /// ffprobe said).
    pub duration_secs: f64,
    /// The stream to transcode (by index); `None` for audio-only files.
    pub video_index: Option<u32>,
    pub audio_only: bool,
}

impl Plan {
    pub fn count(&self) -> u32 {
        segment_count(self.duration_secs)
    }
}

/// The profile a new playlist for this file uses: hardware only when the
/// hub has an encoder that isn't given up on and has either had no failure
/// since its last success or none for a few minutes.
pub fn choose_profile(tools: &Tools, plan: &Plan) -> HlsProfile {
    if plan.audio_only {
        return HlsProfile::Audio;
    }
    let hw = tools.video.hw_accel;
    if let Some(ffmpeg) = &tools.video.ffmpeg
        && matches!(hw, HwAccel::Vaapi | HwAccel::Qsv)
        && video::hw_ready(&video::hw_key(ffmpeg, tools.video.hw_device.as_deref()))
    {
        return if hw == HwAccel::Vaapi {
            HlsProfile::Vaapi
        } else {
            HlsProfile::Qsv
        };
    }
    HlsProfile::Software
}

/// Whether a part request for `profile` still makes sense: the file is what
/// it was (audio-only or not) and a hardware encoder isn't given up on. (A
/// recent failure doesn't refuse a playlist that was already handed out: the
/// next run may well work, and the player has no way to switch profiles.)
fn check_profile(tools: &Tools, plan: &Plan, profile: HlsProfile) -> ApiResult<()> {
    let stale = || {
        ApiErr::new(
            ErrorCode::Conflict,
            "this stream is out of date; reload the file",
        )
    };
    if (profile == HlsProfile::Audio) != plan.audio_only {
        return Err(stale());
    }
    if matches!(profile, HlsProfile::Vaapi | HlsProfile::Qsv) {
        let healthy = tools.video.hw_accel == profile.hw()
            && tools.video.hw_device.is_some()
            && tools.video.ffmpeg.as_ref().is_some_and(|f| {
                video::hw_usable(&video::hw_key(f, tools.video.hw_device.as_deref()))
            });
        if !healthy {
            return Err(ApiErr::new(
                ErrorCode::Conflict,
                "hardware video encoding isn't available right now; reload the file",
            ));
        }
    }
    Ok(())
}

/// The ffmpeg arguments of a run that starts at segment `start`.
fn hls_args(
    url: &str,
    start: u32,
    plan: &Plan,
    profile: HlsProfile,
    enc: &video::Encoder,
) -> Vec<OsString> {
    let os = |s: &str| OsString::from(s);
    let mut a: Vec<OsString> = ["-hide_banner", "-nostdin", "-v", "error", "-nostats"]
        .map(os)
        .to_vec();
    if !plan.audio_only {
        a.extend(enc.device_args.iter().cloned());
    }
    a.extend(video::input_guards().map(os));
    if start > 0 {
        a.push(os("-ss"));
        a.push(format!("{:.3}", f64::from(start) * SEGMENT_SECS).into());
    }
    a.extend([os("-i"), os(url), os("-sn"), os("-dn")]);
    if plan.audio_only {
        a.extend(["-vn", "-map", "0:a:0"].map(os));
        a.extend(["-c:a", "aac", "-b:a", "160k", "-ac", "2", "-ar", "48000"].map(os));
        a.extend(["-frag_duration", "6400000"].map(os));
    } else {
        // Even dimensions, at most MAX_HEIGHT tall.
        let vf = format!(
            "scale=-2:'min({},trunc(ih/2)*2)'{}",
            video::MAX_HEIGHT,
            enc.filter_tail
        );
        a.push(os("-map"));
        match plan.video_index {
            Some(i) => a.push(format!("0:{i}").into()),
            None => a.push(os("0:v:0")),
        }
        a.extend(["-map", "0:a:0?", "-vf"].map(os));
        a.push(vf.into());
        a.extend(enc.codec_args.iter().cloned());
        // No B-frames (so pts == dts: no composition offsets or edit lists),
        // and a keyframe only where a segment starts.
        a.extend(["-bf", "0", "-g", "10000"].map(os));
        if profile == HlsProfile::Software {
            a.extend(["-sc_threshold", "0", "-forced-idr", "1"].map(os));
        }
        a.push(os("-force_key_frames"));
        a.push(format!("expr:gte(t,n_forced*{SEGMENT_SECS})").into());
        a.extend(["-c:a", "aac", "-b:a", "160k", "-ac", "2", "-ar", "48000"].map(os));
        a.extend(["-max_muxing_queue_size", "1024"].map(os));
    }
    a.extend(["-movflags", "frag_keyframe+empty_moov+default_base_moof"].map(os));
    a.extend(["-f", "mp4", "pipe:1"].map(os));
    a
}

// --- sessions and runs --------------------------------------------------------

/// What a request asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    Init,
    Segment(u32),
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct PlanKey {
    node_id: String,
    path: String,
    size: u64,
    mtime_ms: i64,
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct SessionKey {
    file: PlanKey,
    profile: HlsProfile,
}

/// How a run ended.
#[derive(Debug, Clone)]
enum End {
    /// ffmpeg finished: every segment it was going to make is stored.
    Eof,
    /// Nobody asked for anything for a while.
    Idle,
    /// Replaced or dropped.
    Killed,
    /// The hub is shutting down.
    Shutdown,
    Failed(String),
}

#[derive(Clone)]
struct Progress {
    /// The init segment is stored.
    init: bool,
    /// Segments below this (and from the run's start up) are decided: stored,
    /// or skipped because the source has a gap.
    done_upto: u32,
    /// The segment being assembled (or last assembled).
    producing: u32,
    ended: Option<End>,
}

/// What a run shares with the requests waiting on it.
struct RunInner {
    start: u32,
    progress: watch::Sender<Progress>,
    cancel: CancellationToken,
    init: Mutex<Option<CachedFile>>,
    /// The last few finished segments (open files), newest last.
    recent: Mutex<VecDeque<(u32, CachedFile)>>,
    /// Requests waiting for something this run makes. While there are any
    /// the run isn't idle: they asked for it.
    waiters: AtomicU32,
}

impl RunInner {
    fn new(start: u32) -> RunInner {
        let (progress, _) = watch::channel(Progress {
            init: false,
            done_upto: start,
            producing: start,
            ended: None,
        });
        RunInner {
            start,
            progress,
            cancel: CancellationToken::new(),
            init: Mutex::new(None),
            recent: Mutex::new(VecDeque::new()),
            waiters: AtomicU32::new(0),
        }
    }

    fn waiters(&self) -> u32 {
        self.waiters.load(Ordering::Relaxed)
    }

    fn lookup(&self, part: Part) -> Option<CachedFile> {
        match part {
            Part::Init => self.init.lock().expect("hls init poisoned").clone(),
            Part::Segment(n) => self
                .recent
                .lock()
                .expect("hls recent poisoned")
                .iter()
                .find(|(i, _)| *i == n)
                .map(|(_, f)| f.clone()),
        }
    }
}

/// A running ffmpeg and the segments it makes.
struct Run {
    inner: Arc<RunInner>,
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

enum Waited {
    Ready(CachedFile),
    /// The run was replaced, stopped for being idle or lost the part: asking
    /// again (which starts another run) may work.
    Gone(String),
    /// The run failed (ffmpeg, the stream it wrote, the hub): asking again
    /// would fail the same way.
    Failed(String),
    /// The run decided about this segment but it isn't there (evicted at
    /// once, or the source has a gap).
    Missing,
    /// The run reached the end of the file without making it: the media is
    /// shorter than its duration says, and no other run would do better.
    Absent,
    Timeout,
}

impl Run {
    fn alive(&self) -> bool {
        self.inner.progress.borrow().ended.is_none()
    }

    /// Whether this run will produce `part` soon enough to wait for it: init
    /// always, a segment if it hasn't been decided yet and is at most
    /// `AHEAD + 1` past the one being made. (A player asks for the next few
    /// segments at once; each of them asking for a restart would have the
    /// requests kill each other's runs.)
    fn accepts(&self, part: Part) -> bool {
        let p = self.inner.progress.borrow();
        if p.ended.is_some() {
            return false;
        }
        match part {
            Part::Init => true,
            Part::Segment(n) => {
                n >= self.inner.start
                    && n >= p.done_upto
                    && n <= p.producing.saturating_add(AHEAD + 1)
            }
        }
    }

    /// Kills ffmpeg and waits until its slot and lease are released.
    async fn stop(&self) {
        self.inner.cancel.cancel();
        let handle = self.task.lock().expect("hls task poisoned").take();
        if let Some(handle) = handle {
            let _ = handle.await;
        }
    }

    /// Waits for `part`. `_waiting` was made while the session's run lock was
    /// held (see [`Waiting`]) and ends when the wait does.
    async fn wait(&self, part: Part, deadline: tokio::time::Instant, _waiting: Waiting) -> Waited {
        let mut rx = self.inner.progress.subscribe();
        loop {
            let p = rx.borrow_and_update().clone();
            match part {
                Part::Init if p.init => {
                    return match self.inner.lookup(part) {
                        Some(f) => Waited::Ready(f),
                        None => Waited::Gone("the init segment is gone".into()),
                    };
                }
                Part::Segment(n) if p.done_upto > n => {
                    return match self.inner.lookup(part) {
                        Some(f) => Waited::Ready(f),
                        None => Waited::Missing,
                    };
                }
                _ => {}
            }
            if let Some(end) = p.ended {
                return match end {
                    End::Failed(why) => Waited::Failed(why),
                    End::Shutdown => Waited::Failed("the hub is shutting down".into()),
                    End::Eof if matches!(part, Part::Segment(_)) => Waited::Absent,
                    End::Eof | End::Idle | End::Killed => {
                        Waited::Gone("the conversion was stopped".into())
                    }
                };
            }
            match tokio::time::timeout_at(deadline, rx.changed()).await {
                Ok(Ok(())) => {}
                Ok(Err(_)) => return Waited::Gone("the conversion was stopped".into()),
                Err(_) => return Waited::Timeout,
            }
        }
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        self.inner.cancel.cancel();
    }
}

/// A request waiting on a run. While it lives the run can't go idle, and when
/// it ends the idle clock starts from there (a wait can be longer than the
/// idle time). It is made while the session's run lock is held, so nobody can
/// take the run away between finding it and waiting on it.
struct Waiting {
    inner: Arc<RunInner>,
    activity: Arc<Activity>,
}

impl Waiting {
    fn new(inner: Arc<RunInner>, activity: Arc<Activity>) -> Waiting {
        inner.waiters.fetch_add(1, Ordering::Relaxed);
        activity.touch();
        Waiting { inner, activity }
    }
}

impl Drop for Waiting {
    fn drop(&mut self) {
        self.inner.waiters.fetch_sub(1, Ordering::Relaxed);
        self.activity.touch();
    }
}

/// Marks a run as ended if its task goes away without having said so (a
/// panic), so nobody waits for it until their deadline.
struct EndGuard(Arc<RunInner>);

impl Drop for EndGuard {
    fn drop(&mut self) {
        self.0.progress.send_if_modified(|p| {
            if p.ended.is_some() {
                return false;
            }
            p.ended = Some(End::Failed("the conversion stopped unexpectedly".into()));
            true
        });
    }
}

/// Whether a run nobody has asked anything of for `idle` should be stopped:
/// not while a request is waiting on it.
fn run_expired(idle: Duration, run_idle: Duration, waiters: u32) -> bool {
    waiters == 0 && idle >= run_idle
}

/// What a session shares with its run: when somebody last asked, and the
/// highest segment asked for (which sets how far the run may get ahead).
///
/// There are two clocks: the run's, which a request the run can serve keeps
/// alive, and the session's, which any request moves. A player working
/// through cached segments the run can't reach (the run is parked somewhere
/// else) keeps its session but not a useless ffmpeg.
struct Activity {
    base: Instant,
    last_ms: AtomicU64,
    session_ms: AtomicU64,
    highest: watch::Sender<i64>,
}

impl Activity {
    fn now_ms(&self) -> u64 {
        self.base.elapsed().as_millis() as u64
    }

    /// Something asked for the run (or waited on it).
    fn touch(&self) {
        let now = self.now_ms();
        self.last_ms.store(now, Ordering::Relaxed);
        self.session_ms.store(now, Ordering::Relaxed);
    }

    /// Something asked for the session, but not for the run.
    fn touch_session(&self) {
        self.session_ms.store(self.now_ms(), Ordering::Relaxed);
    }

    /// How long the run has gone without a request it could serve.
    fn idle(&self) -> Duration {
        Duration::from_millis(
            self.now_ms()
                .saturating_sub(self.last_ms.load(Ordering::Relaxed)),
        )
    }

    /// How long the session has gone without any request.
    fn session_idle(&self) -> Duration {
        Duration::from_millis(
            self.now_ms()
                .saturating_sub(self.session_ms.load(Ordering::Relaxed)),
        )
    }

    /// A request for `part`. `window` is the first and last segment the live
    /// run could take (`None` without one). A segment inside it raises the
    /// highest segment asked for, which lets the run get ahead, and counts as
    /// activity for the run. One outside it is for something else (a cached
    /// segment far from where the run is parked): raising the mark would set
    /// the parked run off re-encoding what is already cached, and counting it
    /// would keep that run alive for nothing.
    fn ask(&self, part: Part, window: Option<(u32, u32)>) {
        let Part::Segment(n) = part else {
            self.touch();
            return;
        };
        if window.is_some_and(|(first, last)| n < first || n > last) {
            self.touch_session();
            return;
        }
        self.touch();
        let n = i64::from(n);
        self.highest.send_if_modified(|h| {
            let raise = n > *h;
            if raise {
                *h = n;
            }
            raise
        });
    }
}

/// The segments `run` could take: from its start to [`AHEAD`] + 1 past the
/// one it is making (the same reach as [`Run::accepts`]), or `None` if it
/// has ended.
fn run_window(run: Option<&Arc<Run>>) -> Option<(u32, u32)> {
    let run = run.filter(|r| r.alive())?;
    let producing = run.inner.progress.borrow().producing;
    Some((run.inner.start, producing.saturating_add(AHEAD + 1)))
}

struct Session {
    key: SessionKey,
    entry: FileEntry,
    plan: Arc<Plan>,
    shared: Arc<Activity>,
    /// The current run. Held while one is being started.
    run: tokio::sync::Mutex<Option<Arc<Run>>>,
}

struct Registry {
    sessions: HashMap<SessionKey, Arc<Session>>,
    plans: HashMap<PlanKey, (Arc<Plan>, Instant)>,
    swept: Instant,
}

/// The HLS streams being watched: probe results and runs, per file and
/// profile. One per hub, in [`Previews`](super::Previews).
pub struct HlsSessions {
    registry: Mutex<Registry>,
    run_idle_ms: AtomicU64,
}

impl Default for HlsSessions {
    fn default() -> Self {
        Self::new()
    }
}

/// Whether `run` (the session's) may be stopped for its transcode slot.
fn can_release(session: &Session, run: Option<&Arc<Run>>, threshold: Duration) -> bool {
    let Some(run) = run.filter(|r| r.alive() && r.inner.waiters() == 0) else {
        return false;
    };
    // Parked: making a segment further past what was asked for than it may
    // go, so it waits for the player (see `Task::throttle`).
    let producing = i64::from(run.inner.progress.borrow().producing);
    let parked = producing > *session.shared.highest.borrow() + i64::from(AHEAD);
    parked || session.shared.idle() >= threshold
}

/// Outcome of looking for a run for a request.
enum Step {
    Done(CachedFile),
    /// A run will make the part. The request is registered as waiting on it
    /// already (see [`Waiting`]).
    Wait(Arc<Run>, Waiting),
}

fn stopped(why: &str) -> ApiErr {
    ApiErr::new(ErrorCode::Io, format!("couldn't convert this file: {why}"))
}

impl HlsSessions {
    pub fn new() -> HlsSessions {
        HlsSessions {
            registry: Mutex::new(Registry {
                sessions: HashMap::new(),
                plans: HashMap::new(),
                swept: Instant::now(),
            }),
            run_idle_ms: AtomicU64::new(RUN_IDLE.as_millis() as u64),
        }
    }

    /// How long a run may go without a request before it is killed (tests
    /// use a short one). Applies to runs started afterwards.
    #[doc(hidden)]
    pub fn set_run_idle(&self, idle: Duration) {
        self.run_idle_ms
            .store(idle.as_millis().max(1) as u64, Ordering::Relaxed);
    }

    fn run_idle(&self) -> Duration {
        Duration::from_millis(self.run_idle_ms.load(Ordering::Relaxed))
    }

    /// A part was served from the cache: counts as a request for the session
    /// without creating a session or a run. Its run, if there is one, stays
    /// alive and may get ahead only if the part is one the run can reach.
    pub fn note(
        &self,
        node_id: &str,
        path: &str,
        size: u64,
        mtime_ms: i64,
        profile: HlsProfile,
        part: Part,
    ) {
        let key = SessionKey {
            file: PlanKey {
                node_id: node_id.to_string(),
                path: path.to_string(),
                size,
                mtime_ms,
            },
            profile,
        };
        let session = self
            .registry
            .lock()
            .expect("hls registry poisoned")
            .sessions
            .get(&key)
            .cloned();
        let Some(session) = session else { return };
        // The run's reach is only known while nobody is starting or replacing
        // it (that holds the lock, and resets what was asked for anyway).
        match session.run.try_lock() {
            Ok(slot) => session.shared.ask(part, run_window(slot.as_ref())),
            Err(_) => session.shared.touch_session(),
        }
    }

    /// Stops a run so its transcode slot can go to someone else: one that is
    /// parked (it has made what the player asked for and [`AHEAD`] more, so
    /// the player has something to play) or has gone a while without a
    /// request, and nobody is waiting on it; the one idle longest if there
    /// are several. Returns whether a run was stopped.
    pub async fn release_idle_slot(&self) -> bool {
        let threshold = RELEASE_IDLE.min(self.run_idle() / 2);
        let sessions: Vec<Arc<Session>> = self
            .registry
            .lock()
            .expect("hls registry poisoned")
            .sessions
            .values()
            .cloned()
            .collect();
        let releasable = |session: &Session| {
            // (A session that is starting a run holds this lock: not it.)
            let Ok(slot) = session.run.try_lock() else {
                return false;
            };
            can_release(session, slot.as_ref(), threshold)
        };
        let Some(chosen) = sessions
            .into_iter()
            .filter(|s| releasable(s))
            .max_by_key(|s| s.shared.idle())
        else {
            return false;
        };
        let run = {
            let Ok(mut slot) = chosen.run.try_lock() else {
                return false;
            };
            // Asked again in the meantime: leave it.
            if !can_release(&chosen, slot.as_ref(), threshold) {
                return false;
            }
            slot.take()
        };
        match run {
            Some(run) => {
                run.stop().await;
                true
            }
            None => false,
        }
    }

    /// Forgets plans and sessions nobody has used for a while (at most every
    /// half minute).
    fn sweep(reg: &mut Registry) {
        if reg.swept.elapsed() < Duration::from_secs(30) {
            return;
        }
        reg.swept = Instant::now();
        reg.plans.retain(|_, (_, at)| at.elapsed() < SESSION_FORGET);
        reg.sessions.retain(|_, s| {
            if s.shared.session_idle() < SESSION_FORGET {
                return true;
            }
            match s.run.try_lock() {
                Ok(run) => run.as_ref().is_some_and(|r| r.alive()),
                Err(_) => true,
            }
        });
    }

    /// What ffprobe says about the file, remembered for a while. Needs ffprobe
    /// and a known duration.
    pub async fn plan(
        &self,
        state: &Shared,
        tools: &Tools,
        node_id: &str,
        entry: &FileEntry,
    ) -> ApiResult<Arc<Plan>> {
        let key = PlanKey {
            node_id: node_id.to_string(),
            path: entry.path.clone(),
            size: entry.size,
            mtime_ms: entry.mtime_ms.unwrap_or(-1),
        };
        {
            let mut reg = self.registry.lock().expect("hls registry poisoned");
            Self::sweep(&mut reg);
            if let Some((plan, at)) = reg.plans.get_mut(&key) {
                *at = Instant::now();
                return Ok(plan.clone());
            }
        }
        video::reject_dir(entry)?;
        let ffprobe = tools
            .video
            .ffprobe
            .as_ref()
            .ok_or_else(|| super::process::ToolError::Missing("ffprobe".into()))?;
        let lease = state.previews.source.lease(state, node_id, entry).await?;
        let probed = video::probe_url(&state.previews.config, ffprobe, &lease.url).await?;
        drop(lease);
        let duration_secs = probed
            .duration_ms
            .filter(|ms| *ms > 0)
            .map(|ms| ms as f64 / 1000.0)
            .ok_or_else(|| {
                ApiErr::new(
                    ErrorCode::Unsupported,
                    "Keepnet can't tell how long this file is, so it can't convert it for this browser",
                )
            })?;
        check_length(duration_secs)?;
        let video = probed.video();
        if video.is_none() && probed.audio().is_none() {
            return Err(ApiErr::new(
                ErrorCode::Unsupported,
                "this file has no audio or video to play",
            ));
        }
        let plan = Arc::new(Plan {
            duration_secs: playlist_duration(duration_secs, video.and_then(|v| v.frame_rate)),
            video_index: video.map(|v| v.index),
            audio_only: video.is_none(),
        });
        self.registry
            .lock()
            .expect("hls registry poisoned")
            .plans
            .insert(key, (plan.clone(), Instant::now()));
        Ok(plan)
    }

    /// The playlist text for the file.
    pub async fn playlist(
        &self,
        state: &Shared,
        tools: &Tools,
        node_id: &str,
        entry: &FileEntry,
    ) -> ApiResult<String> {
        let plan = self.plan(state, tools, node_id, entry).await?;
        let profile = choose_profile(tools, &plan);
        let version = format!("{}-{}", entry.size, entry.mtime_ms.unwrap_or(-1));
        Ok(playlist_text(
            &encode_name(&entry.name),
            &version,
            profile,
            plan.duration_secs,
        ))
    }

    fn session(
        &self,
        node_id: &str,
        entry: &FileEntry,
        profile: HlsProfile,
        plan: Arc<Plan>,
    ) -> Arc<Session> {
        let key = SessionKey {
            file: PlanKey {
                node_id: node_id.to_string(),
                path: entry.path.clone(),
                size: entry.size,
                mtime_ms: entry.mtime_ms.unwrap_or(-1),
            },
            profile,
        };
        let mut reg = self.registry.lock().expect("hls registry poisoned");
        Self::sweep(&mut reg);
        reg.sessions
            .entry(key.clone())
            .or_insert_with(|| {
                Arc::new(Session {
                    key,
                    entry: entry.clone(),
                    plan,
                    shared: Arc::new(Activity {
                        base: Instant::now(),
                        last_ms: AtomicU64::new(0),
                        session_ms: AtomicU64::new(0),
                        highest: watch::Sender::new(-1),
                    }),
                    run: tokio::sync::Mutex::new(None),
                })
            })
            .clone()
    }

    /// The init segment or a media segment, from the cache or made now. The
    /// caller has checked that the file still has the size and mtime in
    /// `entry`.
    ///
    /// Errors: `invalid_request` for a segment past the end, `conflict` when
    /// the profile no longer fits (reload the playlist), `rate_limited` when
    /// no transcode slot frees up within 20 s, `io`/`timeout` when ffmpeg
    /// fails or is too slow.
    pub async fn part(
        &self,
        state: &Shared,
        tools: &Tools,
        node_id: &str,
        entry: &FileEntry,
        profile: HlsProfile,
        part: Part,
    ) -> ApiResult<Vec<u8>> {
        // One deadline for everything this request does: the slot, starting
        // ffmpeg and waiting for the segment.
        let deadline = tokio::time::Instant::now() + REQUEST_WAIT;
        let plan = self.plan(state, tools, node_id, entry).await?;
        check_profile(tools, &plan, profile)?;
        if let Part::Segment(n) = part
            && n >= plan.count()
        {
            return Err(ApiErr::invalid("there is no such segment"));
        }
        let session = self.session(node_id, entry, profile, plan);
        let mut why = String::new();
        for attempt in 0..3 {
            // (What is asked for is recorded in `run_for`, under the lock that
            // decides about the run: starting one resets it.)
            session.shared.touch();
            let (run, waiting) = match self.run_for(state, tools, &session, part, deadline).await? {
                Step::Done(file) => return read(&file).await,
                Step::Wait(run, waiting) => (run, waiting),
            };
            match run.wait(part, deadline, waiting).await {
                Waited::Ready(file) => return read(&file).await,
                Waited::Timeout => {
                    return Err(ApiErr::new(
                        ErrorCode::Timeout,
                        "converting this part of the video took too long",
                    ));
                }
                Waited::Absent => {
                    return Err(ApiErr::new(
                        ErrorCode::Io,
                        "this part is past the end of the media",
                    ));
                }
                // Asking again only helps when the run was taken away.
                Waited::Failed(reason) => return Err(stopped(&reason)),
                Waited::Gone(reason) => why = reason,
                Waited::Missing => {
                    why = "that part of the file couldn't be made".into();
                    if attempt >= 1 {
                        break;
                    }
                }
            }
        }
        Err(stopped(&why))
    }

    /// Finds what serves `part`: something already made, a run that will
    /// make it soon, or a new run (replacing the current one).
    async fn run_for(
        &self,
        state: &Shared,
        tools: &Tools,
        session: &Arc<Session>,
        part: Part,
        deadline: tokio::time::Instant,
    ) -> ApiResult<Step> {
        let mut slot = tokio::time::timeout_at(deadline, session.run.lock())
            .await
            .map_err(|_| {
                ApiErr::new(
                    ErrorCode::Timeout,
                    "converting this part of the video took too long",
                )
            })?;
        // (An init segment the cache lost is still in the run that made it.
        // Segments aren't taken from the run: they are the cache's to keep or
        // to evict.)
        if part == Part::Init
            && let Some(run) = slot.as_ref()
            && let Some(file) = run.inner.lookup(part)
        {
            session.shared.ask(part, run_window(slot.as_ref()));
            return Ok(Step::Done(file));
        }
        if let Lookup::Hit(file) = state.previews.cache.get(&part_key(session, part)).await {
            session.shared.ask(part, run_window(slot.as_ref()));
            return Ok(Step::Done(file));
        }
        let window = run_window(slot.as_ref());
        if let Some(run) = slot.as_ref()
            && run.accepts(part)
        {
            session.shared.ask(part, window);
            let waiting = Waiting::new(run.inner.clone(), session.shared.clone());
            return Ok(Step::Wait(run.clone(), waiting));
        }
        let start = match part {
            Part::Segment(n) => n,
            Part::Init => (*session.shared.highest.borrow()).max(0) as u32,
        };
        // The old run goes first: with one transcode slot, the new one
        // couldn't start while it held it.
        if let Some(old) = slot.take() {
            old.stop().await;
        }
        let run = Arc::new(
            self.start_run(state, tools, session, start, deadline)
                .await?,
        );
        // The new run starts the record afresh (see `start_run`); this
        // request, and the ones queued on the lock behind it, add to it.
        session.shared.ask(part, run_window(Some(&run)));
        let waiting = Waiting::new(run.inner.clone(), session.shared.clone());
        *slot = Some(run.clone());
        Ok(Step::Wait(run, waiting))
    }

    async fn start_run(
        &self,
        state: &Shared,
        tools: &Tools,
        session: &Arc<Session>,
        start: u32,
        deadline: tokio::time::Instant,
    ) -> ApiResult<Run> {
        let ffmpeg = tools
            .video
            .ffmpeg
            .as_ref()
            .ok_or_else(|| super::process::ToolError::Missing("ffmpeg".into()))?;
        let too_slow = || {
            ApiErr::new(
                ErrorCode::Timeout,
                "converting this part of the video took too long",
            )
        };
        let left = |deadline: tokio::time::Instant| {
            deadline.saturating_duration_since(tokio::time::Instant::now())
        };
        if left(deadline).is_zero() {
            return Err(too_slow());
        }
        // (Stops a parked run of another stream if that is what it takes.)
        let permit = video::acquire_slot(state, SLOT_WAIT.min(left(deadline))).await?;
        let lease = state
            .previews
            .source
            .lease(state, &session.key.file.node_id, &session.entry)
            .await?;

        let profile = session.key.profile;
        let hardware = matches!(profile, HlsProfile::Vaapi | HlsProfile::Qsv);
        let device = tools.video.hw_device.as_deref();
        let health_key = video::hw_key(ffmpeg, device);
        let (enc, first_timeout) = if hardware {
            (video::encoder(profile.hw(), device), HW_FIRST_FRAGMENT)
        } else {
            (video::encoder(HwAccel::None, None), SW_FIRST_FRAGMENT)
        };
        // The request's own deadline may be sooner than the time ffmpeg is
        // allowed; running into it says nothing about the encoder.
        let remaining = left(deadline);
        if remaining.is_zero() {
            return Err(too_slow());
        }
        let cut = remaining < first_timeout;
        let first_timeout = first_timeout.min(remaining);
        let args = hls_args(&lease.url, start, &session.plan, profile, &enc);
        let attempt = match video::start_attempt(ffmpeg, &args, first_timeout).await {
            Ok(a) => {
                if hardware {
                    video::hw_succeeded(&health_key);
                }
                a
            }
            Err(AttemptError::NoOutput(why)) => {
                tracing::warn!(
                    "ffmpeg (HLS {}) produced no output: {why}",
                    profile.as_str()
                );
                return Err(failed_start(
                    hardware && video::hw_fault_in(&why),
                    &health_key,
                ));
            }
            Err(AttemptError::Timeout(after)) if cut => {
                tracing::warn!(
                    "ffmpeg (HLS {}) produced nothing in {} s, and the request's time ran out",
                    profile.as_str(),
                    after.as_secs()
                );
                return Err(too_slow());
            }
            Err(AttemptError::Timeout(after)) if hardware => {
                tracing::warn!(
                    "ffmpeg (HLS {}) produced nothing in {} s",
                    profile.as_str(),
                    after.as_secs()
                );
                // A slow source or a busy machine looks like a hung driver:
                // only a second timeout in a row counts against hardware.
                return Err(failed_start(video::hw_timed_out(&health_key), &health_key));
            }
            Err(AttemptError::Timeout(after)) => {
                return Err(super::process::ToolError::Timeout {
                    tool: "ffmpeg".into(),
                    secs: after.as_secs(),
                }
                .into());
            }
            Err(AttemptError::Spawn(e)) => return Err(e.into()),
        };

        // Everything asked for before this run was for the one it replaces.
        // (Requests that arrive while it starts wait for the session's run
        // lock, which is held, and record what they ask for after it.)
        session.shared.highest.send_replace(i64::from(start));
        session.shared.touch();
        let inner = Arc::new(RunInner::new(start));
        let run_idle = self.run_idle();
        // One line per run (a run is many segments); runs start on a seek.
        let audio = profile == HlsProfile::Audio;
        if !audio && profile == HlsProfile::Software && tools.video.hw_accel != HwAccel::None {
            tracing::info!(
                "HLS run at segment {start} of {}: {}",
                session.entry.path,
                video::software_fallback(
                    tools.video.hw_accel,
                    "was switched off after recent failures when this playlist was made"
                )
            );
        } else {
            tracing::info!(
                "HLS run at segment {start} of {}: encoder {}",
                session.entry.path,
                video::encoder_label(profile.hw(), audio)
            );
        }
        let task = Task {
            state: state.clone(),
            session: session.clone(),
            inner: inner.clone(),
            splitter: Splitter::new(start),
            open: None,
            stdout: Some(attempt.stdout),
            held: Some(Held {
                _process: attempt.process,
                _permit: permit,
                _lease: lease,
            }),
            run_idle,
        };
        let handle = tokio::spawn(task.run(attempt.first));
        Ok(Run {
            inner,
            task: Mutex::new(Some(handle)),
        })
    }
}

/// The error for a run that couldn't start. A hardware encoder at fault
/// (`hardware_fault`) counts against it, and the run isn't retried in
/// software: the player already holds an init segment that wouldn't match.
fn failed_start(hardware_fault: bool, health_key: &str) -> ApiErr {
    if hardware_fault {
        video::hw_failed(health_key);
        ApiErr::new(
            ErrorCode::Io,
            "hardware video encoding failed; reload the file to use software encoding",
        )
    } else {
        ApiErr::new(ErrorCode::Io, "couldn't transcode this file")
    }
}

async fn read(file: &CachedFile) -> ApiResult<Vec<u8>> {
    file.read()
        .await
        .map_err(|_| ApiErr::new(ErrorCode::Io, "the converted part is gone; try again"))
}

fn part_key(session: &Session, part: Part) -> CacheKey {
    let f = &session.key.file;
    let variant = match part {
        Part::Init => Variant::HlsInit(session.key.profile),
        Part::Segment(n) => Variant::HlsSegment(session.key.profile, n),
    };
    CacheKey::new(&f.node_id, &f.path, f.size, Some(f.mtime_ms), variant)
}

/// What a run holds on to. Dropped in field order: ffmpeg dies first, then
/// the slot is freed, then the lease it read from goes away.
struct Held {
    _process: super::process::Supervised,
    _permit: OwnedSemaphorePermit,
    _lease: super::source::SourceLease,
}

/// The segment being assembled.
struct Open {
    index: u32,
    bytes: Vec<u8>,
}

/// The task that reads ffmpeg's output and stores what it finds.
struct Task {
    state: Shared,
    session: Arc<Session>,
    inner: Arc<RunInner>,
    splitter: Splitter,
    open: Option<Open>,
    stdout: Option<ChildStdout>,
    held: Option<Held>,
    run_idle: Duration,
}

impl Task {
    async fn run(mut self, first: Bytes) {
        // However this task ends (a panic included), the run gets marked as
        // ended.
        let _ended = EndGuard(self.inner.clone());
        let end = self.drive(first).await;
        match &end {
            End::Failed(why) => tracing::warn!(
                "HLS run at segment {} of {} stopped: {why}",
                self.inner.start,
                self.session.entry.path
            ),
            other => tracing::debug!(
                "HLS run at segment {} of {} ended: {other:?}",
                self.inner.start,
                self.session.entry.path
            ),
        }
        self.stdout = None;
        // Release ffmpeg, the slot and the lease before anyone is told.
        self.held = None;
        self.inner.progress.send_modify(|p| p.ended = Some(end));
        // Requests that were waiting have had their moment: stop holding the
        // finished segments open (evicting them frees no disk space while a
        // file is open).
        let inner = self.inner.clone();
        tokio::spawn(async move {
            tokio::time::sleep(RECENT_GRACE).await;
            inner.recent.lock().expect("hls recent poisoned").clear();
        });
    }

    fn tick(&self) -> Duration {
        (self.run_idle / 4).clamp(Duration::from_millis(20), Duration::from_secs(5))
    }

    /// Why the run should stop now, if it should.
    fn stop_reason(&self) -> Option<End> {
        if self.inner.cancel.is_cancelled() {
            Some(End::Killed)
        } else if self.state.shutdown.is_cancelled() {
            Some(End::Shutdown)
        } else if run_expired(
            self.session.shared.idle(),
            self.run_idle,
            self.inner.waiters(),
        ) {
            Some(End::Idle)
        } else {
            None
        }
    }

    /// Waits while the run is too far ahead of what has been asked for.
    async fn throttle(&mut self) -> Option<End> {
        let mut highest = self.session.shared.highest.subscribe();
        loop {
            if let Some(end) = self.stop_reason() {
                return Some(end);
            }
            let producing = self.inner.progress.borrow().producing;
            if i64::from(producing) <= *highest.borrow_and_update() + i64::from(AHEAD) {
                return None;
            }
            tokio::select! {
                _ = highest.changed() => {}
                _ = self.inner.cancel.cancelled() => {}
                _ = self.state.shutdown.cancelled() => {}
                _ = tokio::time::sleep(self.tick()) => {}
            }
        }
    }

    async fn drive(&mut self, first: Bytes) -> End {
        if let Err(why) = self.feed(&first).await {
            return End::Failed(why);
        }
        let Some(mut stdout) = self.stdout.take() else {
            return End::Failed("no output".into());
        };
        let mut chunk = vec![0u8; 256 * 1024];
        loop {
            if let Some(end) = self.throttle().await {
                return end;
            }
            let read = tokio::select! {
                r = stdout.read(&mut chunk) => r,
                _ = self.inner.cancel.cancelled() => return End::Killed,
                _ = self.state.shutdown.cancelled() => return End::Shutdown,
                _ = tokio::time::sleep(self.tick()) => continue,
            };
            match read {
                Ok(0) => return self.finish().await,
                Ok(n) => {
                    if let Err(why) = self.feed(&chunk[..n]).await {
                        return End::Failed(why);
                    }
                }
                Err(e) => return End::Failed(format!("reading ffmpeg's output: {e}")),
            }
        }
    }

    /// ffmpeg closed its output: the last segment is whole only if it also
    /// exited cleanly.
    async fn finish(&mut self) -> End {
        let status = match self.held.as_mut() {
            Some(held) => {
                tokio::time::timeout(Duration::from_secs(5), held._process.child_mut().wait()).await
            }
            None => return End::Killed,
        };
        match status {
            Ok(Ok(s)) if s.success() => {}
            Ok(Ok(s)) => return End::Failed(format!("ffmpeg exited with {s}")),
            Ok(Err(e)) => return End::Failed(format!("ffmpeg: {e}")),
            Err(_) => return End::Failed("ffmpeg didn't exit".into()),
        }
        if let Err(e) = self.splitter.finish() {
            return End::Failed(e.to_string());
        }
        if let Some(open) = self.open.take()
            && let Err(why) = self.store_segment(open).await
        {
            return End::Failed(why);
        }
        End::Eof
    }

    async fn feed(&mut self, data: &[u8]) -> Result<(), String> {
        for event in self.splitter.push(data).map_err(|e| e.to_string())? {
            match event {
                Event::Init(bytes) => self.store_init(bytes).await?,
                Event::Fragment { index, moof } => self.begin_fragment(index, moof).await?,
                Event::Mdat(chunk) => {
                    if let Some(open) = self.open.as_mut() {
                        if open.bytes.len() + chunk.len() > MAX_SEGMENT_BYTES {
                            return Err("a segment is too large".into());
                        }
                        open.bytes.extend_from_slice(&chunk);
                    }
                }
            }
        }
        Ok(())
    }

    async fn begin_fragment(&mut self, index: u32, moof: Vec<u8>) -> Result<(), String> {
        if let Some(open) = self.open.as_mut()
            && open.index == index
        {
            open.bytes.extend_from_slice(&moof);
            return Ok(());
        }
        if let Some(done) = self.open.take() {
            self.store_segment(done).await?;
        }
        self.open = Some(Open { index, bytes: moof });
        // Whatever was skipped between the last segment and this one is
        // decided: it isn't coming.
        self.inner.progress.send_modify(|p| {
            p.done_upto = p.done_upto.max(index);
            p.producing = index;
        });
        Ok(())
    }

    /// Writes `bytes` to a scratch file and installs it in the cache.
    async fn cache_put(&self, key: &CacheKey, bytes: &[u8]) -> Result<CachedFile, String> {
        let cache = &self.state.previews.cache;
        let path = cache
            .scratch_dir()
            .join(format!("hls-{}", crate::util::random_token(8)));
        tokio::fs::write(&path, bytes)
            .await
            .map_err(|e| format!("writing a segment: {e}"))?;
        match cache.put(key, &path, self.session.key.profile.mime()).await {
            Ok(file) => Ok(file),
            Err(e) => {
                let _ = tokio::fs::remove_file(&path).await;
                Err(format!("caching a segment: {e}"))
            }
        }
    }

    async fn store_init(&mut self, bytes: Vec<u8>) -> Result<(), String> {
        let key = part_key(&self.session, Part::Init);
        // Runs of one file and profile write the same init: keep the first.
        let file = match self.state.previews.cache.get(&key).await {
            Lookup::Hit(file) => file,
            _ => self.cache_put(&key, &bytes).await?,
        };
        *self.inner.init.lock().expect("hls init poisoned") = Some(file);
        self.inner.progress.send_modify(|p| p.init = true);
        Ok(())
    }

    async fn store_segment(&mut self, open: Open) -> Result<(), String> {
        let key = part_key(&self.session, Part::Segment(open.index));
        let file = self.cache_put(&key, &open.bytes).await?;
        {
            let mut recent = self.inner.recent.lock().expect("hls recent poisoned");
            recent.push_back((open.index, file));
            while recent.len() > RECENT_KEPT {
                recent.pop_front();
            }
        }
        self.inner
            .progress
            .send_modify(|p| p.done_upto = p.done_upto.max(open.index.saturating_add(1)));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    // --- the playlist ---------------------------------------------------------

    fn lines(text: &str) -> Vec<&str> {
        text.lines().collect()
    }

    fn extinfs(text: &str) -> Vec<String> {
        text.lines()
            .filter_map(|l| l.strip_prefix("#EXTINF:"))
            .map(|l| l.trim_end_matches(',').to_string())
            .collect()
    }

    #[test]
    fn counts_and_durations() {
        // (duration, segments, last EXTINF)
        for (d, count, last) in [
            (0.5, 1, "0.500"),
            (6.4, 1, "6.400"),
            (6.41, 2, "0.010"),
            (12.8, 2, "6.400"),
            (30.03, 5, "4.430"),
            (3600.0, 563, "3.200"),
            (7200.5, 1126, "0.500"),
        ] {
            assert_eq!(segment_count(d), count, "{d}");
            let text = playlist_text("clip.mkv", "10-20", HlsProfile::Software, d);
            let lengths = extinfs(&text);
            assert_eq!(lengths.len() as u32, count, "{d}");
            assert_eq!(lengths.last().unwrap(), last, "{d}");
            assert!(lengths[..lengths.len() - 1].iter().all(|l| l == "6.400"));
            // The segments add up to the duration (to the millisecond each).
            let sum: f64 = lengths.iter().map(|l| l.parse::<f64>().unwrap()).sum();
            assert!((sum - d).abs() < 0.001 * f64::from(count), "{d}: {sum}");
        }
        // Degenerate input still gets one segment.
        assert_eq!(segment_count(0.0), 1);
        assert_eq!(segment_count(f64::NAN), 1);
        // No cap below what a request can hold: 48 hours is 27000 segments,
        // and absurd durations saturate instead of wrapping.
        assert_eq!(segment_count(48.0 * 3600.0), 27_000);
        assert_eq!(segment_count(1e9), 156_250_000);
        assert_eq!(segment_count(1e30), u32::MAX);
        // A sliver under a millisecond past a boundary isn't a segment.
        assert_eq!(segment_count(12.8000001), 2);
        assert_eq!(segment_count(19.2), 3);
    }

    #[test]
    fn a_sliver_past_the_last_whole_segment_is_folded_into_it() {
        let fps = Some(24000.0 / 1001.0);
        // 32.023 s (a 768-frame 24000/1001 video muxed with audio): the last
        // segment would start at 32.0 s, where no frame is.
        assert_eq!(segment_count(32.023), 6);
        assert_eq!(segment_count(playlist_duration(32.023, fps)), 5);
        assert_eq!(playlist_duration(32.023, fps), 32.0);
        assert_eq!(playlist_duration(32.023, None), 32.0);
        // Long enough to hold a frame or two at a known frame rate: it stays.
        assert_eq!(playlist_duration(32.2, fps), 32.2);
        assert_eq!(segment_count(playlist_duration(32.2, fps)), 6);
        // Without a frame rate, half a second is folded.
        assert_eq!(playlist_duration(32.2, None), 32.0);
        assert_eq!(playlist_duration(32.6, None), 32.6);
        // A short file is one segment, however short.
        assert_eq!(playlist_duration(0.05, fps), 0.05);
        assert_eq!(segment_count(playlist_duration(0.05, None)), 1);
        assert_eq!(playlist_duration(6.45, fps), 6.4);
        // Exact multiples and whole numbers are left alone.
        for d in [6.4, 12.8, 30.0, 3600.0, 7200.5] {
            assert_eq!(playlist_duration(d, fps), d);
        }
        // Folding is stable: what it returns folds to itself.
        for d in [0.5, 6.45, 12.85, 32.023, 100.03, 3600.05] {
            for fps in [None, Some(30.0), Some(2.0)] {
                let f = playlist_duration(d, fps);
                assert_eq!(playlist_duration(f, fps), f, "{d}");
                assert_eq!(segment_count(f), segment_count(playlist_duration(f, fps)));
            }
        }
    }

    #[test]
    fn a_bogus_duration_is_refused_before_it_makes_a_playlist() {
        let hours = |h: f64| h * 3600.0;
        assert!(check_length(hours(48.0)).is_ok());
        assert!(check_length(0.5).is_ok());
        for secs in [hours(48.0) + 0.001, hours(1000.0), 1e9, 4e12] {
            let err = check_length(secs).unwrap_err();
            assert_eq!(err.0.code, ErrorCode::Unsupported, "{secs}");
            assert!(err.0.message.contains("48 hours"), "{}", err.0.message);
        }
        // What is allowed stays a modest playlist.
        let text = playlist_text("a.mkv", "1-2", HlsProfile::Software, hours(48.0));
        assert_eq!(
            text.lines().filter(|l| l.starts_with("#EXTINF")).count(),
            27_000
        );
        assert!(text.len() < 3 * 1024 * 1024, "{}", text.len());
    }

    #[test]
    fn a_slow_source_folds_a_longer_tail() {
        // Two frames or a tenth of a second, whichever is more.
        assert_eq!(tail_fold_secs(Some(30.0)), 0.1);
        assert_eq!(tail_fold_secs(Some(24.0)), 0.1);
        assert_eq!(tail_fold_secs(Some(5.0)), 0.4);
        assert_eq!(tail_fold_secs(Some(1.0)), 2.0);
        assert_eq!(tail_fold_secs(None), 0.5);
        assert_eq!(tail_fold_secs(Some(0.0)), 0.5);
        assert_eq!(tail_fold_secs(Some(f64::NAN)), 0.5);
        // At 2 fps a frame lasts half a second, so a tail of less than a
        // second may hold no frame that starts in it.
        assert_eq!(playlist_duration(32.4, Some(2.0)), 32.0);
        assert_eq!(playlist_duration(32.9, Some(2.0)), 32.0);
        assert_eq!(playlist_duration(33.0, Some(2.0)), 33.0);
        // The same tail at 30 fps holds twelve frames.
        assert_eq!(playlist_duration(32.4, Some(30.0)), 32.4);
    }

    #[test]
    fn playlist_shape() {
        let text = playlist_text("my%20clip.mkv", "123-456", HlsProfile::Vaapi, 14.0);
        assert_eq!(
            lines(&text),
            vec![
                "#EXTM3U",
                "#EXT-X-VERSION:7",
                "#EXT-X-TARGETDURATION:7",
                "#EXT-X-PLAYLIST-TYPE:VOD",
                "#EXT-X-MEDIA-SEQUENCE:0",
                "#EXT-X-INDEPENDENT-SEGMENTS",
                "#EXT-X-MAP:URI=\"./my%20clip.mkv?v=123-456&p=vaapi&part=init\"",
                "#EXTINF:6.400,",
                "./my%20clip.mkv?v=123-456&p=vaapi&part=0",
                "#EXTINF:6.400,",
                "./my%20clip.mkv?v=123-456&p=vaapi&part=1",
                "#EXTINF:1.200,",
                "./my%20clip.mkv?v=123-456&p=vaapi&part=2",
                "#EXT-X-ENDLIST",
            ]
        );
        assert!(text.ends_with("#EXT-X-ENDLIST\n"));
        let audio = playlist_text("a.flac", "1--1", HlsProfile::Audio, 3.0);
        assert!(audio.contains("v=1--1&p=audio&part=init"));
        assert!(audio.contains("#EXTINF:3.000,\n./a.flac?v=1--1&p=audio&part=0\n"));
    }

    #[test]
    fn names_are_encoded_to_unreserved_characters() {
        assert_eq!(encode_name("clip-1_a.b~c.mkv"), "clip-1_a.b~c.mkv");
        assert_eq!(
            encode_name("my file (1) é&?#/.mkv"),
            "my%20file%20%281%29%20%C3%A9%26%3F%23%2F.mkv"
        );
        // Whatever the name, the URI has no path or query characters in it.
        for name in ["a b", "100%", "+plus", "ü", "a;b=c", "x'y\"z"] {
            let e = encode_name(name);
            assert!(
                e.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-._~%".contains(&b)),
                "{name}: {e}"
            );
        }
    }

    #[test]
    fn profiles_round_trip() {
        for p in [
            HlsProfile::Software,
            HlsProfile::Vaapi,
            HlsProfile::Qsv,
            HlsProfile::Audio,
        ] {
            assert_eq!(HlsProfile::parse(p.as_str()), Some(p));
        }
        assert_eq!(HlsProfile::parse("x264"), None);
        assert_eq!(HlsProfile::parse(""), None);
        assert_eq!(HlsProfile::Audio.mime(), "audio/mp4");
        assert_eq!(HlsProfile::Vaapi.mime(), "video/mp4");
        assert_eq!(HlsProfile::Qsv.hw(), HwAccel::Qsv);
        assert_eq!(HlsProfile::Software.hw(), HwAccel::None);
    }

    // --- synthetic fragmented MP4 ---------------------------------------------

    fn bx(typ: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut out = ((payload.len() + 8) as u32).to_be_bytes().to_vec();
        out.extend_from_slice(typ);
        out.extend_from_slice(payload);
        out
    }

    /// The same with a 64-bit size field.
    fn bx64(typ: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut out = 1u32.to_be_bytes().to_vec();
        out.extend_from_slice(typ);
        out.extend_from_slice(&((payload.len() + 16) as u64).to_be_bytes());
        out.extend_from_slice(payload);
        out
    }

    fn full(typ: &[u8; 4], version: u8, body: &[u8]) -> Vec<u8> {
        let mut p = vec![version, 0, 0, 0];
        p.extend_from_slice(body);
        bx(typ, &p)
    }

    fn trak(id: u32, timescale: u32, handler: &[u8; 4], v1: bool) -> Vec<u8> {
        let mut tkhd = Vec::new();
        let mut mdhd = Vec::new();
        if v1 {
            tkhd.extend_from_slice(&[0; 16]);
            tkhd.extend_from_slice(&id.to_be_bytes());
            tkhd.extend_from_slice(&[0; 40]);
            mdhd.extend_from_slice(&[0; 16]);
        } else {
            tkhd.extend_from_slice(&[0; 8]);
            tkhd.extend_from_slice(&id.to_be_bytes());
            tkhd.extend_from_slice(&[0; 40]);
            mdhd.extend_from_slice(&[0; 8]);
        }
        mdhd.extend_from_slice(&timescale.to_be_bytes());
        mdhd.extend_from_slice(&[0; 8]);
        let mut hdlr = vec![0; 4];
        hdlr.extend_from_slice(handler);
        hdlr.extend_from_slice(&[0; 12]);
        let version = u8::from(v1);
        let mdia = bx(
            b"mdia",
            &[
                full(b"mdhd", version, &mdhd),
                full(b"hdlr", 0, &hdlr),
                bx(b"minf", &[0u8; 4]),
            ]
            .concat(),
        );
        bx(b"trak", &[full(b"tkhd", version, &tkhd), mdia].concat())
    }

    fn header(tracks: &[(u32, u32, &[u8; 4])]) -> Vec<u8> {
        let ftyp = bx(b"ftyp", b"isom\0\0\0\x01isomavc1");
        let traks: Vec<u8> = tracks
            .iter()
            .enumerate()
            .flat_map(|(i, (id, ts, h))| trak(*id, *ts, h, i % 2 == 1))
            .collect();
        let moov = bx(b"moov", &[full(b"mvhd", 0, &[0; 96]), traks].concat());
        [ftyp, moov].concat()
    }

    /// A moof with one traf per `(track, tfdt, version)`.
    fn moof(trafs: &[(u32, u64, u8)], sequence: u32) -> Vec<u8> {
        let mut payload = full(b"mfhd", 0, &sequence.to_be_bytes());
        for (track, time, version) in trafs {
            let tfhd = full(b"tfhd", 0, &track.to_be_bytes());
            let tfdt = if *version == 1 {
                full(b"tfdt", 1, &time.to_be_bytes())
            } else {
                full(b"tfdt", 0, &(*time as u32).to_be_bytes())
            };
            let trun = full(b"trun", 0, &[0, 0, 0, 0]);
            payload.extend(bx(b"traf", &[tfhd, tfdt, trun].concat()));
        }
        bx(b"moof", &payload)
    }

    fn fragment(trafs: &[(u32, u64, u8)], data: &[u8]) -> Vec<u8> {
        [moof(trafs, 1), bx(b"mdat", data)].concat()
    }

    fn collect(splitter: &mut Splitter, stream: &[u8], piece: usize) -> Vec<Event> {
        let mut events = Vec::new();
        for chunk in stream.chunks(piece) {
            events.extend(splitter.push(chunk).unwrap());
        }
        splitter.finish().unwrap();
        events
    }

    /// `(index, tfdt of the first traf, mfhd sequence)` of a Fragment event.
    fn describe(e: &Event) -> Option<(u32, u64, u32)> {
        let Event::Fragment { index, moof } = e else {
            return None;
        };
        let plan = plan_moof(moof).unwrap();
        Some((
            *index,
            plan.tfdts[0].read(moof).unwrap(),
            get_u32(moof, plan.mfhd_sequence).unwrap(),
        ))
    }

    const VIDEO: u32 = 12800;
    const AUDIO: u32 = 48000;

    fn two_tracks() -> Vec<u8> {
        header(&[(1, VIDEO, b"vide"), (2, AUDIO, b"soun")])
    }

    #[test]
    fn splits_the_header_and_the_fragments() {
        let mut stream = two_tracks();
        stream.extend(fragment(&[(1, 0, 1), (2, 0, 1)], b"first"));
        stream.extend(fragment(
            &[(1, u64::from(VIDEO) * 64 / 10, 1), (2, 307_200, 1)],
            b"second!",
        ));
        // Any way of cutting the stream gives the same events.
        let whole = collect(&mut Splitter::new(0), &stream, stream.len());
        let bytes_of = |events: &[Event]| -> Vec<u8> {
            events
                .iter()
                .flat_map(|e| match e {
                    Event::Init(b) | Event::Mdat(b) => b.clone(),
                    Event::Fragment { moof, .. } => moof.clone(),
                })
                .collect()
        };
        for piece in [1, 5, 100] {
            let cut = collect(&mut Splitter::new(0), &stream, piece);
            assert_eq!(bytes_of(&cut), bytes_of(&whole), "pieces of {piece}");
        }
        assert!(
            matches!(&whole[0], Event::Init(b) if &b[4..8] == b"ftyp" && b.len() == two_tracks().len())
        );
        assert_eq!(describe(&whole[1]), Some((0, 0, 1)));
        assert_eq!(whole[2], Event::Mdat(bx(b"mdat", b"first")));
        assert_eq!(
            describe(&whole[3]),
            Some((1, 64 * u64::from(VIDEO) / 10, 1001))
        );
        assert_eq!(whole[4], Event::Mdat(bx(b"mdat", b"second!")));
        assert_eq!(whole.len(), 5);
    }

    #[test]
    fn timestamps_and_sequence_numbers_continue_across_runs() {
        // A run started at segment 4 (25.6 s): ffmpeg's own timestamps start
        // at 0 again, and the splitter adds 25.6 s in each track's timescale.
        let mut stream = two_tracks();
        stream.extend(fragment(&[(1, 0, 1), (2, 0, 0)], b"a"));
        stream.extend(fragment(
            &[(1, u64::from(VIDEO) * 64 / 10, 1), (2, 307_200, 0)],
            b"b",
        ));
        let events = collect(&mut Splitter::new(4), &stream, 17);
        let video_offset = 25.6 * f64::from(VIDEO);
        assert_eq!(
            describe(&events[1]),
            Some((4, video_offset.round() as u64, 4001))
        );
        assert_eq!(
            describe(&events[3]),
            Some((
                5,
                (video_offset + 64.0 * f64::from(VIDEO) / 10.0).round() as u64,
                5001
            ))
        );
        // The audio track got its own offset, in its own timescale (a version
        // 0 tfdt, which still fits).
        let Event::Fragment { moof: first, .. } = &events[1] else {
            panic!()
        };
        let plan = plan_moof(first).unwrap();
        assert_eq!(plan.tfdts.len(), 2);
        assert_eq!(plan.tfdts[1].track, 2);
        assert_eq!(
            plan.tfdts[1].read(first).unwrap(),
            (25.6 * f64::from(AUDIO)).round() as u64
        );
        // The sizes didn't change (trun offsets stay valid).
        assert_eq!(first.len(), moof(&[(1, 0, 1), (2, 0, 0)], 1).len());
    }

    #[test]
    fn a_version_0_tfdt_that_would_overflow_is_an_error() {
        let mut stream = two_tracks();
        stream.extend(fragment(&[(1, 0, 0)], b"a"));
        // 4 billion ticks of video at 12800 is long past 0xFFFFFFFF once
        // 3.4e5 seconds are added: start the run at segment 60000 (384000 s).
        let mut s = Splitter::new(60_000);
        let err = s.push(&stream).unwrap_err();
        assert!(err.to_string().contains("version 0"), "{err}");
    }

    #[test]
    fn sixty_four_bit_box_sizes() {
        let ftyp = bx64(b"ftyp", b"isom\0\0\0\x01");
        // ftyp with a 64-bit size, then the normal moov.
        let normal = two_tracks();
        let ftyp_len = u32::from_be_bytes(normal[..4].try_into().unwrap()) as usize;
        let mut stream = ftyp.clone();
        stream.extend_from_slice(&normal[ftyp_len..]);
        // A moof whose own size is 64-bit, and a 64-bit mdat.
        let small = moof(&[(1, 0, 1)], 1);
        let mut big = 1u32.to_be_bytes().to_vec();
        big.extend_from_slice(b"moof");
        big.extend_from_slice(&((small.len() + 8) as u64).to_be_bytes());
        big.extend_from_slice(&small[8..]);
        stream.extend(&big);
        stream.extend(bx64(b"mdat", b"0123456789"));
        let events = collect(&mut Splitter::new(1), &stream, 5);
        assert!(
            matches!(&events[0], Event::Init(b) if b.len() == ftyp.len() + normal.len() - ftyp_len)
        );
        let Event::Fragment { index, moof: out } = &events[1] else {
            panic!("{events:?}")
        };
        assert_eq!(*index, 1);
        // The 64-bit header is kept as it was.
        assert_eq!(&out[..4], &1u32.to_be_bytes());
        let plan = plan_moof(out).unwrap();
        assert_eq!(
            plan.tfdts[0].read(out).unwrap(),
            (6.4 * f64::from(VIDEO)).round() as u64
        );
        let mdat: Vec<u8> = events[2..]
            .iter()
            .flat_map(|e| match e {
                Event::Mdat(b) => b.clone(),
                _ => panic!(),
            })
            .collect();
        assert_eq!(mdat, bx64(b"mdat", b"0123456789"));
    }

    #[test]
    fn a_track_fragment_without_a_timestamp_is_an_error() {
        // A traf that lacks its tfdt (or tfhd) can't be placed in the file's
        // timeline, and passing it on would put it at the wrong time.
        let traf = |parts: &[Vec<u8>]| bx(b"traf", &parts.concat());
        let mfhd = full(b"mfhd", 0, &1u32.to_be_bytes());
        let tfhd = full(b"tfhd", 0, &1u32.to_be_bytes());
        let tfdt = full(b"tfdt", 0, &0u32.to_be_bytes());
        let trun = full(b"trun", 0, &[0, 0, 0, 0]);
        let whole = |trafs: Vec<Vec<u8>>| {
            let mut stream = two_tracks();
            stream.extend(bx(b"moof", &[vec![mfhd.clone()], trafs].concat().concat()));
            stream.extend(bx(b"mdat", b"x"));
            stream
        };
        // Complete: fine.
        let ok = whole(vec![traf(&[tfhd.clone(), tfdt.clone(), trun.clone()])]);
        assert!(Splitter::new(0).push(&ok).is_ok());
        // One of two trafs lacks the tfdt: the whole fragment is refused.
        let no_tfdt = whole(vec![
            traf(&[tfhd.clone(), tfdt.clone(), trun.clone()]),
            traf(&[full(b"tfhd", 0, &2u32.to_be_bytes()), trun.clone()]),
        ]);
        let err = Splitter::new(0).push(&no_tfdt).unwrap_err();
        assert!(err.to_string().contains("tfdt"), "{err}");
        let no_tfhd = whole(vec![traf(&[tfdt, trun])]);
        assert!(Splitter::new(0).push(&no_tfhd).is_err());
    }

    #[test]
    fn other_boxes_are_dropped_and_broken_streams_are_errors() {
        let mut stream = two_tracks();
        stream.extend(bx(b"free", &[0; 100]));
        stream.extend(bx(b"styp", b"msdh"));
        stream.extend(fragment(&[(1, 0, 1)], b"a"));
        stream.extend(bx(b"mfra", &[0; 40]));
        let events = collect(&mut Splitter::new(0), &stream, 1000);
        assert_eq!(events.len(), 3);

        // Truncated in the middle of a box.
        let mut s = Splitter::new(0);
        s.push(&stream[..stream.len() - 70]).unwrap();
        assert!(s.finish().is_err());
        let mut s = Splitter::new(0);
        s.push(&two_tracks()[..30]).unwrap();
        assert!(s.finish().is_err());
        // An mdat without a moof, a moof before the header, a track the
        // header doesn't know, a size 0 box.
        let mut s = Splitter::new(0);
        assert!(s.push(&bx(b"mdat", b"x")).is_err());
        let mut s = Splitter::new(0);
        assert!(s.push(&moof(&[(1, 0, 1)], 1)).is_err());
        let mut s = Splitter::new(0);
        let mut bad = two_tracks();
        bad.extend(moof(&[(9, 0, 1)], 1));
        assert!(s.push(&bad).is_err());
        let mut s = Splitter::new(0);
        assert!(s.push(&[0, 0, 0, 0, b'm', b'd', b'a', b't']).is_err());
        // A box that claims to be smaller than its header.
        let mut s = Splitter::new(0);
        assert!(s.push(&[0, 0, 0, 4, b'f', b't', b'y', b'p']).is_err());
    }

    #[test]
    fn fragments_are_assigned_to_segments() {
        let secs = |t: f64| (t * f64::from(VIDEO)).round() as u64;
        let indices = |times: &[f64], start: u32| -> Vec<u32> {
            let mut stream = two_tracks();
            // Times are relative to the run's start (as ffmpeg writes them).
            for t in times {
                stream.extend(fragment(&[(1, secs(*t), 1)], b"x"));
            }
            collect(&mut Splitter::new(start), &stream, 4096)
                .iter()
                .filter_map(|e| describe(e).map(|(i, _, _)| i))
                .collect()
        };
        // Normal: one fragment per segment.
        assert_eq!(indices(&[0.0, 6.4, 12.8, 19.2], 0), vec![0, 1, 2, 3]);
        // A run that started at segment 3.
        assert_eq!(indices(&[0.0, 6.4], 3), vec![3, 4]);
        // A keyframe in the middle of a segment (a scene cut the encoder
        // took) stays in it, and the next boundary starts the next one.
        assert_eq!(indices(&[0.0, 3.1, 6.4, 9.0, 12.8], 0), vec![0, 0, 1, 1, 2]);
        // A boundary keyframe a frame or two late.
        assert_eq!(indices(&[0.0, 6.4417, 12.8834], 0), vec![0, 1, 2]);
        // Early by a frame.
        assert_eq!(indices(&[0.0, 6.36, 12.76], 0), vec![0, 1, 2]);
        // Near a boundary but past the slack is still the old segment.
        assert_eq!(indices(&[0.0, 6.1], 0), vec![0, 0]);
        // Indices never go backwards.
        assert_eq!(indices(&[0.0, 6.4, 6.0, 12.8], 0), vec![0, 1, 1, 2]);
        // A gap in the source: segment 1 isn't produced.
        assert_eq!(indices(&[0.0, 12.8], 0), vec![0, 2]);

        assert_eq!(assign_index(0.0, None), 0);
        assert_eq!(assign_index(6.4, None), 1);
        assert_eq!(assign_index(6.64, None), 1);
        assert_eq!(assign_index(6.66, None), 1); // still the segment it's in
        assert_eq!(assign_index(6.0, Some(3)), 3);
        assert_eq!(assign_index(-1.0, None), 0);
    }

    #[test]
    fn the_first_audio_fragment_one_frame_long() {
        // Audio only: AAC priming makes the first fragment 1024 samples
        // longer, so every later one starts 21 ms past its boundary.
        let frame = 1024u64;
        let a = |n: u64| n * 300 * frame + frame; // after fragment 0, n segments
        let mut stream = header(&[(1, AUDIO, b"soun")]);
        stream.extend(fragment(&[(1, 0, 1)], b"a"));
        for n in 1..=3 {
            stream.extend(fragment(&[(1, a(n), 1)], b"a"));
        }
        let events = collect(&mut Splitter::new(0), &stream, 333);
        let got: Vec<u32> = events
            .iter()
            .filter_map(|e| describe(e).map(|(i, _, _)| i))
            .collect();
        assert_eq!(got, vec![0, 1, 2, 3]);
        // The same from a run that started at segment 2.
        let events = collect(&mut Splitter::new(2), &stream, 333);
        let got: Vec<u32> = events
            .iter()
            .filter_map(|e| describe(e).map(|(i, _, _)| i))
            .collect();
        assert_eq!(got, vec![2, 3, 4, 5]);
    }

    #[test]
    fn a_fragment_without_the_video_track_goes_by_the_audio_one() {
        let mut stream = two_tracks();
        stream.extend(fragment(&[(1, 0, 1), (2, 0, 1)], b"a"));
        // The video ended; only audio is left, 5.3 s in.
        stream.extend(fragment(&[(2, 5 * 48_000 + 14_400, 1)], b"b"));
        let events = collect(&mut Splitter::new(0), &stream, 99);
        let got: Vec<u32> = events
            .iter()
            .filter_map(|e| describe(e).map(|(i, _, _)| i))
            .collect();
        assert_eq!(got, vec![0, 0]);
    }

    // --- runs and sessions ------------------------------------------------------

    fn test_run(start: u32) -> Arc<Run> {
        Arc::new(Run {
            inner: Arc::new(RunInner::new(start)),
            task: Mutex::new(None),
        })
    }

    fn progress(run: &Run, done_upto: u32, producing: u32) {
        run.inner.progress.send_modify(|p| {
            p.done_upto = done_upto;
            p.producing = producing;
        });
    }

    fn test_session(hls: &HlsSessions, name: &str) -> Arc<Session> {
        let entry = FileEntry::new(name, format!("/{name}"), keepnet_proto::EntryKind::File, 10);
        let plan = Arc::new(Plan {
            duration_secs: 60.0,
            video_index: Some(0),
            audio_only: false,
        });
        hls.session("node", &entry, HlsProfile::Software, plan)
    }

    #[test]
    fn a_run_takes_the_next_few_segments_asked_at_once() {
        // A player asks for k, k+1 and k+2 together while the run is making k:
        // none of them is a reason to start over.
        let run = test_run(4);
        assert!(run.accepts(Part::Init));
        for n in 4..=(4 + AHEAD + 1) {
            assert!(run.accepts(Part::Segment(n)), "{n}");
        }
        assert!(!run.accepts(Part::Segment(4 + AHEAD + 2)));
        // Before the run's start: another run.
        assert!(!run.accepts(Part::Segment(3)));
        // The run moves on: what it has decided isn't its to make again, and
        // the window moves with it.
        progress(&run, 7, 7);
        assert!(!run.accepts(Part::Segment(6)));
        assert!(run.accepts(Part::Segment(7)));
        assert!(run.accepts(Part::Segment(7 + AHEAD + 1)));
        assert!(!run.accepts(Part::Segment(7 + AHEAD + 2)));
        // An ended run takes nothing.
        run.inner.progress.send_modify(|p| p.ended = Some(End::Eof));
        assert!(!run.accepts(Part::Init) && !run.accepts(Part::Segment(7)));
    }

    #[test]
    fn a_run_somebody_waits_on_is_not_idle() {
        let ms = Duration::from_millis;
        assert!(!run_expired(ms(59_000), ms(60_000), 0));
        assert!(run_expired(ms(60_000), ms(60_000), 0));
        // A request can wait longer than the idle time (90 s against 60 s).
        assert!(!run_expired(ms(80_000), ms(60_000), 1));
        assert!(!run_expired(ms(80_000), ms(60_000), 3));
        assert!(run_expired(ms(80_000), ms(60_000), 0));
    }

    #[tokio::test]
    async fn waiting_counts_and_restarts_the_idle_clock() {
        let hls = HlsSessions::new();
        let session = test_session(&hls, "w.mkv");
        let run = test_run(0);
        std::thread::sleep(Duration::from_millis(40));
        assert!(session.shared.idle() >= Duration::from_millis(40));
        let waiting = Waiting::new(run.inner.clone(), session.shared.clone());
        assert_eq!(run.inner.waiters(), 1);
        assert!(session.shared.idle() < Duration::from_millis(30));
        std::thread::sleep(Duration::from_millis(40));
        drop(waiting);
        assert_eq!(run.inner.waiters(), 0);
        // The wait ending is activity too: the run isn't killed the moment
        // somebody finishes waiting for it.
        assert!(session.shared.idle() < Duration::from_millis(30));

        // wait() holds the count while it waits, and a part that is already
        // there needs no wait.
        let deadline = tokio::time::Instant::now() + Duration::from_millis(150);
        let run2 = run.clone();
        let shared = session.shared.clone();
        let waiter = tokio::spawn(async move {
            let waiting = Waiting::new(run2.inner.clone(), shared);
            run2.wait(Part::Segment(0), deadline, waiting).await
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(run.inner.waiters(), 1);
        assert!(matches!(waiter.await.unwrap(), Waited::Timeout));
        assert_eq!(run.inner.waiters(), 0);
    }

    #[tokio::test]
    async fn how_a_wait_ends_decides_whether_to_ask_again() {
        let hls = HlsSessions::new();
        let session = test_session(&hls, "e.mkv");
        let ended = |end: End, part: Part| {
            let run = test_run(0);
            run.inner.progress.send_modify(|p| p.ended = Some(end));
            let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
            let shared = session.shared.clone();
            async move {
                let waiting = Waiting::new(run.inner.clone(), shared);
                run.wait(part, deadline, waiting).await
            }
        };
        let seg = Part::Segment(1);
        assert!(matches!(ended(End::Killed, seg).await, Waited::Gone(_)));
        assert!(matches!(ended(End::Idle, seg).await, Waited::Gone(_)));
        assert!(matches!(ended(End::Eof, Part::Init).await, Waited::Gone(_)));
        assert!(matches!(ended(End::Eof, seg).await, Waited::Absent));
        // A failure is final: another run would fail the same way.
        assert!(matches!(
            ended(End::Failed("boom".into()), seg).await,
            Waited::Failed(w) if w == "boom"
        ));
        assert!(matches!(ended(End::Shutdown, seg).await, Waited::Failed(_)));
    }

    #[test]
    fn a_task_that_dies_ends_its_run() {
        let inner = Arc::new(RunInner::new(0));
        {
            let _guard = EndGuard(inner.clone());
            assert!(inner.progress.borrow().ended.is_none());
        }
        assert!(matches!(
            inner.progress.borrow().ended,
            Some(End::Failed(_))
        ));
        // What the task already said stands.
        let inner = Arc::new(RunInner::new(0));
        inner.progress.send_modify(|p| p.ended = Some(End::Eof));
        drop(EndGuard(inner.clone()));
        assert!(matches!(inner.progress.borrow().ended, Some(End::Eof)));
        // A panic runs the guard as well.
        let inner = Arc::new(RunInner::new(0));
        let other = inner.clone();
        let result = std::panic::catch_unwind(move || {
            let _guard = EndGuard(other);
            panic!("the run task fell over");
        });
        assert!(result.is_err());
        assert!(matches!(
            inner.progress.borrow().ended,
            Some(End::Failed(_))
        ));
    }

    #[tokio::test]
    async fn a_panicking_task_leaves_nobody_waiting() {
        let hls = HlsSessions::new();
        let session = test_session(&hls, "p.mkv");
        let run = test_run(0);
        let guard = EndGuard(run.inner.clone());
        let task = tokio::spawn(async move {
            let _guard = guard;
            panic!("the run task fell over");
        });
        assert!(task.await.unwrap_err().is_panic());
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        let waiting = Waiting::new(run.inner.clone(), session.shared.clone());
        let waited = run.wait(Part::Segment(0), deadline, waiting).await;
        assert!(
            matches!(waited, Waited::Failed(_)),
            "ended at once, not at the deadline"
        );
    }

    #[test]
    fn a_cached_part_counts_for_the_session_that_exists() {
        let hls = HlsSessions::new();
        let session = test_session(&hls, "c.mkv");
        std::thread::sleep(Duration::from_millis(40));
        assert!(session.shared.idle() >= Duration::from_millis(40));
        assert_eq!(*session.shared.highest.borrow(), -1);

        hls.note(
            "node",
            "/c.mkv",
            10,
            -1,
            HlsProfile::Software,
            Part::Segment(4),
        );
        assert!(session.shared.idle() < Duration::from_millis(30));
        assert_eq!(*session.shared.highest.borrow(), 4);
        // It only ever goes up, and the init segment doesn't move it.
        hls.note(
            "node",
            "/c.mkv",
            10,
            -1,
            HlsProfile::Software,
            Part::Segment(2),
        );
        hls.note("node", "/c.mkv", 10, -1, HlsProfile::Software, Part::Init);
        assert_eq!(*session.shared.highest.borrow(), 4);

        // Other files, versions and profiles aren't this session; and no
        // session is made for them.
        let before = hls.registry.lock().unwrap().sessions.len();
        hls.note(
            "node",
            "/other.mkv",
            10,
            -1,
            HlsProfile::Software,
            Part::Segment(9),
        );
        hls.note(
            "node",
            "/c.mkv",
            11,
            -1,
            HlsProfile::Software,
            Part::Segment(9),
        );
        hls.note(
            "node",
            "/c.mkv",
            10,
            -1,
            HlsProfile::Vaapi,
            Part::Segment(9),
        );
        hls.note(
            "elsewhere",
            "/c.mkv",
            10,
            -1,
            HlsProfile::Software,
            Part::Segment(9),
        );
        assert_eq!(hls.registry.lock().unwrap().sessions.len(), before);
        assert_eq!(*session.shared.highest.borrow(), 4);
    }

    #[tokio::test]
    async fn a_cached_part_out_of_the_runs_reach_leaves_the_run_alone() {
        let hls = HlsSessions::new();
        let session = test_session(&hls, "r.mkv");
        let run = test_run(5);
        *session.run.lock().await = Some(run.clone());
        session.shared.highest.send_replace(5);
        let note = |n: u32| {
            hls.note(
                "node",
                "/r.mkv",
                10,
                -1,
                HlsProfile::Software,
                Part::Segment(n),
            )
        };
        std::thread::sleep(Duration::from_millis(60));

        // Cached segments far past the parked run (producing 5, so up to 8 is
        // its to make) are the player's business: the run isn't released to
        // re-encode 5..34, and it isn't kept alive by them either. The
        // session is.
        for n in [9, 30, 31, 32] {
            note(n);
        }
        assert_eq!(*session.shared.highest.borrow(), 5);
        assert!(session.shared.idle() >= Duration::from_millis(50));
        assert!(session.shared.session_idle() < Duration::from_millis(30));
        // Nor is what is behind it (cached, from an earlier run).
        note(2);
        assert_eq!(*session.shared.highest.borrow(), 5);
        assert!(session.shared.idle() >= Duration::from_millis(50));

        // What the run can reach counts as before.
        note(7);
        assert_eq!(*session.shared.highest.borrow(), 7);
        assert!(session.shared.idle() < Duration::from_millis(30));
        note(8);
        assert_eq!(*session.shared.highest.borrow(), 8);
        note(9);
        assert_eq!(*session.shared.highest.borrow(), 8);

        // A run that has ended, or none at all, bounds nothing.
        run.inner.progress.send_modify(|p| p.ended = Some(End::Eof));
        note(30);
        assert_eq!(*session.shared.highest.borrow(), 30);

        // While a run is being started, the session lock is held: only the
        // session is touched (the start resets what was asked for anyway).
        let session = test_session(&hls, "s.mkv");
        let guard = session.run.lock().await;
        std::thread::sleep(Duration::from_millis(60));
        hls.note(
            "node",
            "/s.mkv",
            10,
            -1,
            HlsProfile::Software,
            Part::Segment(4),
        );
        assert_eq!(*session.shared.highest.borrow(), -1);
        assert!(session.shared.idle() >= Duration::from_millis(50));
        assert!(session.shared.session_idle() < Duration::from_millis(30));
        drop(guard);
    }

    #[test]
    fn what_is_asked_after_a_run_starts_lets_it_reach_the_segment() {
        // A waiter for start + 3 is taken by the run (`accepts`) and the
        // throttle must let the run make that segment: the record of what was
        // asked has to hold it, whatever was asked before the start.
        let hls = HlsSessions::new();
        let session = test_session(&hls, "q.mkv");
        let start = 4;
        let run = test_run(start);
        // Before: a request from the old run's time, far off.
        session.shared.ask(Part::Segment(20), None);
        // What `start_run` does, then what the requests queued behind it do.
        session.shared.highest.send_replace(i64::from(start));
        let part = Part::Segment(start + AHEAD + 1);
        assert!(run.accepts(part));
        session.shared.ask(part, run_window(Some(&run)));
        let highest = *session.shared.highest.borrow();
        assert_eq!(highest, i64::from(start + AHEAD + 1));
        // The run, making `start + 3`, isn't held back by the throttle.
        progress(&run, start, start + AHEAD + 1);
        assert!(i64::from(run.inner.progress.borrow().producing) <= highest + i64::from(AHEAD));
    }

    #[tokio::test]
    async fn a_parked_run_is_released_for_its_slot_without_waiting_for_idle() {
        let hls = HlsSessions::new();
        // The idle limit is long: only being parked can release.
        hls.set_run_idle(Duration::from_secs(600));
        let session = test_session(&hls, "k.mkv");
        let run = test_run(5);
        *session.run.lock().await = Some(run.clone());
        session.shared.highest.send_replace(5);
        // Making 7 with 5 asked for: the player has what it needs.
        progress(&run, 7, 7);
        assert!(!hls.release_idle_slot().await, "7 is within reach of 5");
        // Making 8: it waits for the player, holding a slot for nothing.
        progress(&run, 8, 8);
        let waiting = Waiting::new(run.inner.clone(), session.shared.clone());
        assert!(!hls.release_idle_slot().await, "somebody waits on it");
        drop(waiting);
        // A request that moves the mark lets it make more: not parked.
        session.shared.ask(Part::Segment(6), None);
        assert!(!hls.release_idle_slot().await);
        session.shared.highest.send_replace(5);
        assert!(hls.release_idle_slot().await);
        assert!(run.inner.cancel.is_cancelled());
    }

    #[test]
    fn a_run_isnt_released_for_being_quiet_for_less_than_a_segment() {
        // A player asks for a segment every 6.4 s: a stricter limit than that
        // would have two viewers take each other's runs.
        assert!(RELEASE_IDLE >= Duration::from_secs(10));
        assert!(RELEASE_IDLE > Duration::from_secs_f64(SEGMENT_SECS));
    }

    #[tokio::test]
    async fn a_parked_run_gives_up_its_slot_but_a_busy_one_does_not() {
        let hls = HlsSessions::new();
        // (Half of this is the threshold: 10 ms.)
        hls.set_run_idle(Duration::from_millis(20));
        let a = test_session(&hls, "a.mkv");
        let b = test_session(&hls, "b.mkv");
        let (run_a, run_b) = (test_run(0), test_run(0));
        *a.run.lock().await = Some(run_a.clone());
        *b.run.lock().await = Some(run_b.clone());

        // Nothing has been idle long enough yet.
        assert!(!hls.release_idle_slot().await);
        tokio::time::sleep(Duration::from_millis(40)).await;

        // B is waited on, A is the one that isn't.
        let waiting = Waiting::new(run_b.inner.clone(), b.shared.clone());
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(hls.release_idle_slot().await);
        assert!(a.run.lock().await.is_none());
        assert!(run_a.inner.cancel.is_cancelled());
        assert!(b.run.lock().await.is_some());
        assert!(!run_b.inner.cancel.is_cancelled());
        // Nothing else to stop: B has a waiter.
        assert!(!hls.release_idle_slot().await);
        // Once nobody waits, and it has been quiet since, B can go too.
        drop(waiting);
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(hls.release_idle_slot().await);
        assert!(run_b.inner.cancel.is_cancelled());
        assert!(!hls.release_idle_slot().await);
    }

    #[tokio::test]
    async fn the_run_that_went_longest_without_a_request_is_the_one_stopped() {
        let hls = HlsSessions::new();
        hls.set_run_idle(Duration::from_millis(20));
        let old = test_session(&hls, "old.mkv");
        let new = test_session(&hls, "new.mkv");
        let (run_old, run_new) = (test_run(0), test_run(0));
        *old.run.lock().await = Some(run_old.clone());
        *new.run.lock().await = Some(run_new.clone());
        tokio::time::sleep(Duration::from_millis(30)).await;
        new.shared.ask(Part::Segment(0), None);
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(hls.release_idle_slot().await);
        assert!(run_old.inner.cancel.is_cancelled());
        assert!(!run_new.inner.cancel.is_cancelled());
        // A session that is busy starting a run (its lock is held) is left alone.
        let guard = new.run.lock().await;
        assert!(!hls.release_idle_slot().await);
        drop(guard);
    }

    // --- the ffmpeg command line ----------------------------------------------

    fn strings(args: Vec<OsString>) -> Vec<String> {
        args.iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect()
    }

    fn after<'a>(a: &'a [String], flag: &str) -> &'a str {
        let i = a.iter().position(|x| x == flag).unwrap();
        &a[i + 1]
    }

    #[test]
    fn video_command_line() {
        let plan = Plan {
            duration_secs: 60.0,
            video_index: Some(2),
            audio_only: false,
        };
        let sw = video::encoder(HwAccel::None, None);
        let a = strings(hls_args("http://x/y", 4, &plan, HlsProfile::Software, &sw));
        let pos = |s: &str| a.iter().position(|x| x == s).unwrap();
        assert_eq!(after(&a, "-ss"), "25.600");
        assert!(pos("-ss") < pos("-i") && pos("-protocol_whitelist") < pos("-i"));
        assert!(pos("-max_alloc") < pos("-i") && pos("-format_whitelist") < pos("-i"));
        assert_eq!(after(&a, "-map"), "0:2");
        assert!(a.contains(&"0:a:0?".to_string()));
        assert!(a.contains(&"libx264".to_string()));
        assert_eq!(after(&a, "-bf"), "0");
        assert_eq!(after(&a, "-g"), "10000");
        assert_eq!(after(&a, "-sc_threshold"), "0");
        assert_eq!(after(&a, "-forced-idr"), "1");
        assert_eq!(after(&a, "-force_key_frames"), "expr:gte(t,n_forced*6.4)");
        assert_eq!(after(&a, "-ar"), "48000");
        assert_eq!(after(&a, "-ac"), "2");
        assert_eq!(after(&a, "-b:a"), "160k");
        assert_eq!(after(&a, "-vf"), "scale=-2:'min(1080,trunc(ih/2)*2)'");
        assert_eq!(
            after(&a, "-movflags"),
            "frag_keyframe+empty_moov+default_base_moof"
        );
        assert_eq!(&a[a.len() - 3..], ["-f", "mp4", "pipe:1"]);
        assert!(!a.contains(&"-frag_duration".to_string()));

        // From the start: no seek. Hardware: its device, filter tail and
        // codec, and none of the libx264-only options.
        let hw = video::encoder(HwAccel::Vaapi, Some(Path::new("/dev/dri/renderD128")));
        let a = strings(hls_args("http://x/y", 0, &plan, HlsProfile::Vaapi, &hw));
        assert!(!a.contains(&"-ss".to_string()));
        assert!(a.contains(&"h264_vaapi".to_string()));
        assert!(a.contains(&"-init_hw_device".to_string()));
        assert!(after(&a, "-vf").ends_with("format=nv12,hwupload"));
        assert!(!a.contains(&"-sc_threshold".to_string()));
        assert_eq!(after(&a, "-bf"), "0");
    }

    #[test]
    fn audio_command_line() {
        let plan = Plan {
            duration_secs: 60.0,
            video_index: None,
            audio_only: true,
        };
        let enc = video::encoder(HwAccel::None, None);
        let a = strings(hls_args("http://x/y", 2, &plan, HlsProfile::Audio, &enc));
        assert_eq!(after(&a, "-ss"), "12.800");
        assert!(a.contains(&"-vn".to_string()));
        assert_eq!(after(&a, "-map"), "0:a:0");
        assert_eq!(after(&a, "-frag_duration"), "6400000");
        assert_eq!(after(&a, "-ar"), "48000");
        assert!(!a.iter().any(|x| x.contains("libx264") || x == "-vf"));
        assert_eq!(&a[a.len() - 3..], ["-f", "mp4", "pipe:1"]);
    }
}
