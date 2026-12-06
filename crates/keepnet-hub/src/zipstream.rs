//! A streaming zip writer: "store" method, data descriptors, ZIP64 and UTF-8
//! names. It never seeks and never buffers file data: the caller writes each
//! piece the writer returns, in order, and feeds the writer the CRC-32 and
//! size it computed while streaming.
//!
//! Usage per file: `start_file` (returns the local header), write the file
//! bytes yourself while calling [`ZipWriter::data_written`], then
//! `finish_file` (returns the data descriptor). Folders use `add_dir`. At the
//! end `finish` returns the central directory and end records.
//!
//! ZIP64: an entry is written with ZIP64 structures when the caller says so
//! (`zip64 = true`, decided from the size known before streaming; use
//! [`needs_zip64`]). The end of the archive uses ZIP64 records when there are
//! more than 65,535 entries or the directory or any offset passes 4 GiB.

/// Sizes and offsets at or above this need ZIP64.
pub const ZIP64_LIMIT: u64 = 0xFFFF_FFFF;
const MAX_ENTRIES_CLASSIC: usize = 0xFFFF;

const SIG_LOCAL: u32 = 0x0403_4b50;
const SIG_DESCRIPTOR: u32 = 0x0807_4b50;
const SIG_CENTRAL: u32 = 0x0201_4b50;
const SIG_EOCD: u32 = 0x0605_4b50;
const SIG_EOCD64: u32 = 0x0606_4b50;
const SIG_LOCATOR64: u32 = 0x0706_4b50;

const FLAG_DESCRIPTOR: u16 = 1 << 3;
const FLAG_UTF8: u16 = 1 << 11;

const VERSION_DEFAULT: u16 = 20;
const VERSION_ZIP64: u16 = 45;
/// "Made by": Unix, spec 4.5.
const VERSION_MADE_BY: u16 = (3 << 8) | 45;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ZipError {
    #[error("entry grew past 4 GiB but was not started as ZIP64")]
    NeedsZip64,
    #[error("entry name is longer than 65535 bytes")]
    NameTooLong,
    #[error("no file is open")]
    NoOpenFile,
}

/// Whether a file of `size` bytes must be written as a ZIP64 entry.
pub fn needs_zip64(size: u64) -> bool {
    size >= ZIP64_LIMIT
}

struct Entry {
    name: Vec<u8>,
    flags: u16,
    time: u16,
    date: u16,
    crc: u32,
    size: u64,
    offset: u64,
    zip64: bool,
    dir: bool,
}

struct OpenFile {
    name: Vec<u8>,
    time: u16,
    date: u16,
    offset: u64,
    zip64: bool,
}

#[derive(Default)]
pub struct ZipWriter {
    offset: u64,
    entries: Vec<Entry>,
    open: Option<OpenFile>,
}

fn u16le(out: &mut Vec<u8>, v: u16) {
    out.extend_from_slice(&v.to_le_bytes());
}
fn u32le(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}
fn u64le(out: &mut Vec<u8>, v: u64) {
    out.extend_from_slice(&v.to_le_bytes());
}

impl ZipWriter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Bytes emitted so far (including data accounted with `data_written`).
    pub fn offset(&self) -> u64 {
        self.offset
    }

    pub fn entry_count(&self) -> usize {
        self.entries.len()
    }

    /// Starts a file entry and returns its local header.
    pub fn start_file(
        &mut self,
        name: &str,
        mtime_ms: Option<i64>,
        zip64: bool,
    ) -> Result<Vec<u8>, ZipError> {
        let name = name.as_bytes().to_vec();
        if name.len() > 0xFFFF {
            return Err(ZipError::NameTooLong);
        }
        let (time, date) = dos_datetime(mtime_ms);
        let mut out = Vec::with_capacity(30 + name.len() + 20);
        u32le(&mut out, SIG_LOCAL);
        u16le(
            &mut out,
            if zip64 {
                VERSION_ZIP64
            } else {
                VERSION_DEFAULT
            },
        );
        u16le(&mut out, FLAG_DESCRIPTOR | FLAG_UTF8);
        u16le(&mut out, 0); // store
        u16le(&mut out, time);
        u16le(&mut out, date);
        u32le(&mut out, 0); // crc: in the descriptor
        let size_field = if zip64 { 0xFFFF_FFFF } else { 0 };
        u32le(&mut out, size_field); // compressed size
        u32le(&mut out, size_field); // uncompressed size
        u16le(&mut out, name.len() as u16);
        u16le(&mut out, if zip64 { 20 } else { 0 });
        out.extend_from_slice(&name);
        if zip64 {
            u16le(&mut out, 1);
            u16le(&mut out, 16);
            u64le(&mut out, 0);
            u64le(&mut out, 0);
        }
        self.open = Some(OpenFile {
            name,
            time,
            date,
            offset: self.offset,
            zip64,
        });
        self.offset += out.len() as u64;
        Ok(out)
    }

    /// Accounts for `len` file bytes the caller wrote after the header.
    pub fn data_written(&mut self, len: u64) {
        self.offset += len;
    }

    /// Ends the open file and returns its data descriptor.
    pub fn finish_file(&mut self, crc: u32, size: u64) -> Result<Vec<u8>, ZipError> {
        let f = self.open.take().ok_or(ZipError::NoOpenFile)?;
        if !f.zip64 && size >= ZIP64_LIMIT {
            return Err(ZipError::NeedsZip64);
        }
        let mut out = Vec::with_capacity(24);
        u32le(&mut out, SIG_DESCRIPTOR);
        u32le(&mut out, crc);
        if f.zip64 {
            u64le(&mut out, size);
            u64le(&mut out, size);
        } else {
            u32le(&mut out, size as u32);
            u32le(&mut out, size as u32);
        }
        self.offset += out.len() as u64;
        self.entries.push(Entry {
            name: f.name,
            flags: FLAG_DESCRIPTOR | FLAG_UTF8,
            time: f.time,
            date: f.date,
            crc,
            size,
            offset: f.offset,
            zip64: f.zip64,
            dir: false,
        });
        Ok(out)
    }

    /// A folder entry. `name` gets a trailing `/` if it lacks one.
    pub fn add_dir(&mut self, name: &str, mtime_ms: Option<i64>) -> Result<Vec<u8>, ZipError> {
        let mut name = name.as_bytes().to_vec();
        if name.last() != Some(&b'/') {
            name.push(b'/');
        }
        if name.len() > 0xFFFF {
            return Err(ZipError::NameTooLong);
        }
        let (time, date) = dos_datetime(mtime_ms);
        let mut out = Vec::with_capacity(30 + name.len());
        u32le(&mut out, SIG_LOCAL);
        u16le(&mut out, VERSION_DEFAULT);
        u16le(&mut out, FLAG_UTF8);
        u16le(&mut out, 0);
        u16le(&mut out, time);
        u16le(&mut out, date);
        u32le(&mut out, 0);
        u32le(&mut out, 0);
        u32le(&mut out, 0);
        u16le(&mut out, name.len() as u16);
        u16le(&mut out, 0);
        out.extend_from_slice(&name);
        self.entries.push(Entry {
            name,
            flags: FLAG_UTF8,
            time,
            date,
            crc: 0,
            size: 0,
            offset: self.offset,
            zip64: false,
            dir: true,
        });
        self.offset += out.len() as u64;
        Ok(out)
    }

    /// The central directory and end-of-archive records.
    pub fn finish(&mut self) -> Vec<u8> {
        let cd_offset = self.offset;
        let mut out = Vec::with_capacity(self.entries.len() * 80 + 128);
        for e in &self.entries {
            let big_offset = e.offset >= ZIP64_LIMIT;
            let mut extra = Vec::new();
            if e.zip64 || big_offset {
                let mut fields = Vec::new();
                if e.zip64 {
                    u64le(&mut fields, e.size);
                    u64le(&mut fields, e.size);
                }
                if big_offset {
                    u64le(&mut fields, e.offset);
                }
                u16le(&mut extra, 1);
                u16le(&mut extra, fields.len() as u16);
                extra.extend_from_slice(&fields);
            }
            let needs64 = e.zip64 || big_offset;
            u32le(&mut out, SIG_CENTRAL);
            u16le(&mut out, VERSION_MADE_BY);
            u16le(
                &mut out,
                if needs64 {
                    VERSION_ZIP64
                } else {
                    VERSION_DEFAULT
                },
            );
            u16le(&mut out, e.flags);
            u16le(&mut out, 0);
            u16le(&mut out, e.time);
            u16le(&mut out, e.date);
            u32le(&mut out, e.crc);
            let size32 = if e.zip64 { 0xFFFF_FFFF } else { e.size as u32 };
            u32le(&mut out, size32);
            u32le(&mut out, size32);
            u16le(&mut out, e.name.len() as u16);
            u16le(&mut out, extra.len() as u16);
            u16le(&mut out, 0); // comment
            u16le(&mut out, 0); // disk number
            u16le(&mut out, 0); // internal attributes
            let attrs: u32 = if e.dir {
                (0o040_755 << 16) | 0x10
            } else {
                0o100_644 << 16
            };
            u32le(&mut out, attrs);
            u32le(
                &mut out,
                if big_offset {
                    0xFFFF_FFFF
                } else {
                    e.offset as u32
                },
            );
            out.extend_from_slice(&e.name);
            out.extend_from_slice(&extra);
        }
        let cd_size = out.len() as u64;
        let count = self.entries.len();
        let zip64_end =
            count > MAX_ENTRIES_CLASSIC || cd_offset >= ZIP64_LIMIT || cd_size >= ZIP64_LIMIT;
        if zip64_end {
            let eocd64_offset = cd_offset + cd_size;
            u32le(&mut out, SIG_EOCD64);
            u64le(&mut out, 44);
            u16le(&mut out, VERSION_MADE_BY);
            u16le(&mut out, VERSION_ZIP64);
            u32le(&mut out, 0);
            u32le(&mut out, 0);
            u64le(&mut out, count as u64);
            u64le(&mut out, count as u64);
            u64le(&mut out, cd_size);
            u64le(&mut out, cd_offset);
            u32le(&mut out, SIG_LOCATOR64);
            u32le(&mut out, 0);
            u64le(&mut out, eocd64_offset);
            u32le(&mut out, 1);
        }
        u32le(&mut out, SIG_EOCD);
        u16le(&mut out, 0);
        u16le(&mut out, 0);
        let count16 = if zip64_end { 0xFFFF } else { count as u16 };
        u16le(&mut out, count16);
        u16le(&mut out, count16);
        u32le(
            &mut out,
            if zip64_end {
                0xFFFF_FFFF
            } else {
                cd_size as u32
            },
        );
        u32le(
            &mut out,
            if zip64_end {
                0xFFFF_FFFF
            } else {
                cd_offset as u32
            },
        );
        u16le(&mut out, 0);
        self.offset += out.len() as u64;
        out
    }
}

/// MS-DOS time and date (UTC) for a Unix-ms timestamp; 1980-01-01 when
/// unknown or out of range.
pub fn dos_datetime(mtime_ms: Option<i64>) -> (u16, u16) {
    const DEFAULT: (u16, u16) = (0, (1 << 5) | 1);
    let Some(ms) = mtime_ms else { return DEFAULT };
    let secs = ms.div_euclid(1000);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    if !(1980..=2107).contains(&y) {
        return DEFAULT;
    }
    let time = ((rem / 3600) << 11) | (((rem % 3600) / 60) << 5) | ((rem % 60) / 2);
    let date = ((y - 1980) << 9) | ((m as i64) << 5) | d as i64;
    (time as u16, date as u16)
}

/// Days since 1970-01-01 to (year, month, day).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (y + i64::from(m <= 2), m, d)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Read};

    /// Builds an archive from `(name, Some(data))` files and `(name, None)` dirs.
    fn build(items: &[(&str, Option<&[u8]>)], force_zip64: bool) -> Vec<u8> {
        let mut w = ZipWriter::new();
        let mut out = Vec::new();
        for (name, data) in items {
            match data {
                Some(data) => {
                    out.extend(
                        w.start_file(name, Some(1_700_000_000_000), force_zip64)
                            .unwrap(),
                    );
                    out.extend_from_slice(data);
                    w.data_written(data.len() as u64);
                    let crc = crc32fast::hash(data);
                    out.extend(w.finish_file(crc, data.len() as u64).unwrap());
                }
                None => out.extend(w.add_dir(name, None).unwrap()),
            }
        }
        out.extend(w.finish());
        assert_eq!(
            w.offset(),
            out.len() as u64,
            "offset tracking matches the bytes"
        );
        out
    }

    fn read_all(bytes: Vec<u8>) -> Vec<(String, Vec<u8>, bool)> {
        let mut z = zip::ZipArchive::new(Cursor::new(bytes)).unwrap();
        let mut out = Vec::new();
        for i in 0..z.len() {
            let mut f = z.by_index(i).unwrap();
            let mut data = Vec::new();
            f.read_to_end(&mut data).unwrap();
            out.push((f.name().unwrap().to_string(), data, f.is_dir()));
        }
        out
    }

    #[test]
    fn classic_archive_round_trips() {
        let big: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
        let bytes = build(
            &[
                ("a.txt", Some(b"hello")),
                ("dir/", None),
                ("dir/ünï.bin", Some(&big)),
                ("empty.txt", Some(b"")),
            ],
            false,
        );
        let got = read_all(bytes);
        assert_eq!(got.len(), 4);
        assert_eq!(got[0], ("a.txt".into(), b"hello".to_vec(), false));
        assert_eq!(got[1], ("dir/".into(), vec![], true));
        assert_eq!(got[2].0, "dir/ünï.bin");
        assert_eq!(got[2].1, big);
        assert_eq!(got[3], ("empty.txt".into(), vec![], false));
    }

    #[test]
    fn zip64_entries_read_back() {
        let bytes = build(&[("x.txt", Some(b"zip64 body")), ("d/", None)], true);
        let got = read_all(bytes);
        assert_eq!(got[0], ("x.txt".into(), b"zip64 body".to_vec(), false));
        assert!(got[1].2);
    }

    #[test]
    fn many_entries_use_zip64_end_records() {
        let n = 70_000usize;
        let mut w = ZipWriter::new();
        let mut out = Vec::new();
        for i in 0..n {
            out.extend(w.start_file(&format!("f{i}"), None, false).unwrap());
            out.extend(w.finish_file(0, 0).unwrap());
        }
        out.extend(w.finish());
        let z = zip::ZipArchive::new(Cursor::new(out)).unwrap();
        assert_eq!(z.len(), n);
    }

    fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
        hay.windows(needle.len()).position(|w| w == needle)
    }

    #[test]
    fn huge_offsets_and_sizes_are_zip64_in_the_directory() {
        // Pretend a 5 GiB file was streamed without producing its bytes.
        let mut w = ZipWriter::new();
        let five_gib = 5u64 << 30;
        assert!(needs_zip64(five_gib));
        let header = w.start_file("big.bin", None, true).unwrap();
        // Local header: version 45, sizes 0xFFFFFFFF with a zip64 extra.
        assert_eq!(&header[4..6], &45u16.to_le_bytes());
        assert_eq!(&header[18..26], &[0xFF; 8]);
        w.data_written(five_gib);
        let desc = w.finish_file(0xDEAD_BEEF, five_gib).unwrap();
        assert_eq!(desc.len(), 24, "zip64 descriptor has 8-byte sizes");
        assert_eq!(&desc[8..16], &five_gib.to_le_bytes());
        // A small file after it sits at an offset beyond 4 GiB.
        w.start_file("after.txt", None, false).unwrap();
        w.data_written(3);
        w.finish_file(1, 3).unwrap();
        let tail = w.finish();

        // Zip64 end records are present and carry the real directory offset.
        let eocd64 = find(&tail, &SIG_EOCD64.to_le_bytes()).expect("zip64 end record");
        let cd_offset = u64::from_le_bytes(tail[eocd64 + 48..eocd64 + 56].try_into().unwrap());
        assert!(cd_offset > five_gib);
        assert!(find(&tail, &SIG_LOCATOR64.to_le_bytes()).is_some());
        let eocd = find(&tail, &SIG_EOCD.to_le_bytes()).unwrap();
        assert_eq!(
            &tail[eocd + 16..eocd + 20],
            &[0xFF; 4],
            "classic offset is the marker"
        );
        // Second central entry: classic offset field is the marker and the
        // real offset lives in its zip64 extra.
        let first = find(&tail, &SIG_CENTRAL.to_le_bytes()).unwrap();
        let second = first + 46 + "big.bin".len() + 20; // header + name + (4 + 16) extra
        assert_eq!(&tail[second..second + 4], &SIG_CENTRAL.to_le_bytes());
        assert_eq!(&tail[second + 42..second + 46], &[0xFF; 4]);
        let extra_at = second + 46 + "after.txt".len();
        assert_eq!(&tail[extra_at..extra_at + 2], &1u16.to_le_bytes());
        let real_offset = u64::from_le_bytes(tail[extra_at + 4..extra_at + 12].try_into().unwrap());
        assert!(real_offset > five_gib);
    }

    #[test]
    fn small_file_cannot_grow_past_4gib_without_zip64() {
        let mut w = ZipWriter::new();
        w.start_file("f", None, false).unwrap();
        assert_eq!(w.finish_file(0, ZIP64_LIMIT), Err(ZipError::NeedsZip64));
        assert_eq!(w.finish_file(0, 1), Err(ZipError::NoOpenFile));
    }

    #[test]
    fn dos_dates() {
        assert_eq!(dos_datetime(None), (0, 0x21));
        // 2023-11-14 22:13:20 UTC
        let (t, d) = dos_datetime(Some(1_700_000_000_000));
        assert_eq!(d, ((2023 - 1980) << 9) | (11 << 5) | 14);
        assert_eq!(t, (22 << 11) | (13 << 5) | 10);
        assert_eq!(
            dos_datetime(Some(0)),
            (0, 0x21),
            "1970 is before the DOS epoch"
        );
    }

    #[test]
    fn long_names_are_rejected() {
        let mut w = ZipWriter::new();
        let name = "x".repeat(70_000);
        assert_eq!(
            w.start_file(&name, None, false).unwrap_err(),
            ZipError::NameTooLong
        );
    }
}
