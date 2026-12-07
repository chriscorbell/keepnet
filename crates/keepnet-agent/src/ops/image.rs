//! Image size for the Details pane, read from the file's header only.
//!
//! The `imagesize` crate walks a file's structure (JPEG segments, PNG chunks,
//! the boxes of a HEIC) with seeks, which skips over metadata without reading
//! it. On top of that the reader here refuses to look past [`MAX_PREFIX`]
//! bytes: a JPEG whose size marker sits deeper than that (a huge embedded
//! preview or profile in front of it), a corrupt file that makes the parser
//! wander, or a file that is not an image at all costs a bounded amount of
//! reading, and the size is simply left out. Pixels are never decoded.
//!
//! Known gaps: a JPEG's EXIF orientation is not applied, so a photo taken on
//! its side reports its stored width and height (HEIC and AVIF rotation boxes
//! are applied by the crate). Camera RAW files are left out because the first
//! image in a TIFF-style RAW is often a small preview, not the photo.

use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::Path;

/// How far into a file the size may be looked for. A JPEG's EXIF, XMP and
/// colour profile segments (each up to 64 KB) come before its size marker and
/// normally add up to well under this; the 8 KB read buffer means a typical
/// file costs one or two reads of that size.
pub const MAX_PREFIX: u64 = 512 * 1024;

/// True for a file name whose extension names an image format whose first
/// size in the file is the picture's size.
pub fn has_size_in_header(name: &str) -> bool {
    let Some((stem, ext)) = name.rsplit_once('.') else {
        return false;
    };
    !stem.is_empty()
        && matches!(
            ext.to_ascii_lowercase().as_str(),
            "jpg"
                | "jpeg"
                | "png"
                | "gif"
                | "webp"
                | "avif"
                | "heic"
                | "heif"
                | "bmp"
                | "tif"
                | "tiff"
                | "ico"
                | "psd"
                | "jxl"
        )
}

/// The width and height in pixels of the image at `path`, or `None` when it
/// is not a regular file, its format isn't recognized, or the header doesn't
/// hold a size within [`MAX_PREFIX`] bytes.
pub fn dimensions(path: &Path) -> Option<(u32, u32)> {
    let file = open(path).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    dimensions_of(Bounded::new(
        BufReader::with_capacity(8 * 1024, file),
        MAX_PREFIX,
    ))
}

/// Opens without ever blocking on a pipe or a device that took the place of
/// the file since it was looked at.
fn open(path: &Path) -> io::Result<File> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path)
    }
    #[cfg(not(unix))]
    {
        File::open(path)
    }
}

fn dimensions_of<R: BufRead + Seek>(reader: R) -> Option<(u32, u32)> {
    let size = imagesize::reader_size(reader).ok()?;
    let (width, height) = (
        u32::try_from(size.width).ok()?,
        u32::try_from(size.height).ok()?,
    );
    (width > 0 && height > 0).then_some((width, height))
}

/// A reader that ends, and refuses to seek, past `limit` bytes.
struct Bounded<R> {
    inner: R,
    limit: u64,
    pos: u64,
}

impl<R: BufRead + Seek> Bounded<R> {
    fn new(inner: R, limit: u64) -> Self {
        Bounded {
            inner,
            limit,
            pos: 0,
        }
    }
}

impl<R: BufRead + Seek> Read for Bounded<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let room = usize::try_from(self.limit.saturating_sub(self.pos)).unwrap_or(usize::MAX);
        let want = buf.len().min(room);
        if want == 0 {
            return Ok(0);
        }
        let n = self.inner.read(&mut buf[..want])?;
        self.pos += n as u64;
        Ok(n)
    }
}

impl<R: BufRead + Seek> BufRead for Bounded<R> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        let room = usize::try_from(self.limit.saturating_sub(self.pos)).unwrap_or(usize::MAX);
        let buf = self.inner.fill_buf()?;
        Ok(&buf[..buf.len().min(room)])
    }

    fn consume(&mut self, amt: usize) {
        self.inner.consume(amt);
        self.pos += amt as u64;
    }
}

impl<R: BufRead + Seek> Seek for Bounded<R> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let at = self.inner.seek(to)?;
        if at > self.limit {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "past the part of the file that is looked at",
            ));
        }
        self.pos = at;
        Ok(at)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn png(w: u32, h: u32) -> Vec<u8> {
        let mut b = b"\x89PNG\r\n\x1a\n".to_vec();
        b.extend_from_slice(&13u32.to_be_bytes());
        b.extend_from_slice(b"IHDR");
        b.extend_from_slice(&w.to_be_bytes());
        b.extend_from_slice(&h.to_be_bytes());
        b.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
        b
    }

    fn gif(w: u16, h: u16) -> Vec<u8> {
        let mut b = b"GIF89a".to_vec();
        b.extend_from_slice(&w.to_le_bytes());
        b.extend_from_slice(&h.to_le_bytes());
        b.extend_from_slice(&[0, 0, 0, 0x3B]);
        b
    }

    /// A JPEG with `padding` bytes of EXIF-like metadata before its size.
    fn jpeg(w: u16, h: u16, padding: usize) -> Vec<u8> {
        let mut b = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10];
        b.extend_from_slice(b"JFIF\0\x01\x01\0\0\x01\0\x01\0\0");
        // APP1 segments of at most 64 KB each.
        let mut left = padding;
        while left > 0 {
            let n = left.min(60_000);
            b.extend_from_slice(&[0xFF, 0xE1]);
            b.extend_from_slice(&u16::try_from(n + 2).unwrap().to_be_bytes());
            b.extend(std::iter::repeat_n(0u8, n));
            left -= n;
        }
        b.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x11, 8]);
        b.extend_from_slice(&h.to_be_bytes());
        b.extend_from_slice(&w.to_be_bytes());
        b.extend_from_slice(&[3, 1, 0x22, 0, 2, 0x11, 1, 3, 0x11, 1]);
        b.extend_from_slice(&[0xFF, 0xD9]);
        b
    }

    fn webp_vp8x(w: u32, h: u32) -> Vec<u8> {
        let mut b = b"RIFF".to_vec();
        b.extend_from_slice(&22u32.to_le_bytes());
        b.extend_from_slice(b"WEBPVP8X");
        b.extend_from_slice(&10u32.to_le_bytes());
        b.extend_from_slice(&[0; 4]);
        b.extend_from_slice(&(w - 1).to_le_bytes()[..3]);
        b.extend_from_slice(&(h - 1).to_le_bytes()[..3]);
        b
    }

    fn webp_vp8l(w: u32, h: u32) -> Vec<u8> {
        let mut b = b"RIFF".to_vec();
        b.extend_from_slice(&17u32.to_le_bytes());
        b.extend_from_slice(b"WEBPVP8L");
        b.extend_from_slice(&5u32.to_le_bytes());
        b.push(0x2F);
        b.extend_from_slice(&((w - 1) | ((h - 1) << 14)).to_le_bytes());
        b
    }

    fn bmp(w: i32, h: i32) -> Vec<u8> {
        let mut b = b"BM".to_vec();
        b.extend_from_slice(&[0; 12]);
        b.extend_from_slice(&40u32.to_le_bytes());
        b.extend_from_slice(&w.to_le_bytes());
        b.extend_from_slice(&h.to_le_bytes());
        b.extend_from_slice(&[1, 0, 24, 0]);
        b.extend_from_slice(&[0; 24]);
        b
    }

    fn boxed(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut b = u32::try_from(body.len() + 8)
            .unwrap()
            .to_be_bytes()
            .to_vec();
        b.extend_from_slice(kind);
        b.extend_from_slice(body);
        b
    }

    /// A HEIC or AVIF container with just the boxes that hold the size, and
    /// a rotation box when `turned` is a quarter turn.
    fn heif(brand: &[u8; 4], w: u32, h: u32, turned: Option<u8>) -> Vec<u8> {
        let mut ispe = vec![0; 4];
        ispe.extend_from_slice(&w.to_be_bytes());
        ispe.extend_from_slice(&h.to_be_bytes());
        let mut ipco = boxed(b"ispe", &ispe);
        if let Some(turn) = turned {
            ipco.extend(boxed(b"irot", &[turn]));
        }
        let iprp = boxed(b"iprp", &boxed(b"ipco", &ipco));
        let mut meta_body = vec![0; 4];
        meta_body.extend(iprp);
        let mut ftyp = brand.to_vec();
        ftyp.extend_from_slice(&[0; 4]);
        ftyp.extend_from_slice(b"mif1");
        ftyp.extend_from_slice(brand);
        let mut b = boxed(b"ftyp", &ftyp);
        b.extend(boxed(b"meta", &meta_body));
        b
    }

    fn of(bytes: &[u8]) -> Option<(u32, u32)> {
        dimensions_of(Bounded::new(Cursor::new(bytes.to_vec()), MAX_PREFIX))
    }

    #[test]
    fn the_size_comes_from_the_header_of_each_format() {
        assert_eq!(of(&png(640, 480)), Some((640, 480)));
        assert_eq!(of(&gif(32, 16)), Some((32, 16)));
        assert_eq!(of(&jpeg(1920, 1080, 0)), Some((1920, 1080)));
        assert_eq!(of(&webp_vp8x(4000, 3000)), Some((4000, 3000)));
        assert_eq!(of(&webp_vp8l(321, 123)), Some((321, 123)));
        assert_eq!(of(&bmp(100, 50)), Some((100, 50)));
        assert_eq!(of(&heif(b"heic", 4032, 3024, None)), Some((4032, 3024)));
        assert_eq!(of(&heif(b"avif", 800, 600, None)), Some((800, 600)));
        // A quarter turn swaps them, as the picture is shown.
        assert_eq!(of(&heif(b"heic", 4032, 3024, Some(1))), Some((3024, 4032)));
    }

    #[test]
    fn a_jpeg_with_large_metadata_in_front_still_has_a_size() {
        assert_eq!(of(&jpeg(800, 600, 200_000)), Some((800, 600)));
    }

    #[test]
    fn a_size_marker_past_the_bound_is_left_out() {
        let far = jpeg(800, 600, usize::try_from(MAX_PREFIX).unwrap() + 100_000);
        assert_eq!(of(&far), None);
    }

    #[test]
    fn corrupt_and_foreign_data_has_no_size() {
        assert_eq!(of(b""), None);
        assert_eq!(of(b"just some text, not a picture at all"), None);
        // Truncated headers.
        let png = png(10, 10);
        assert_eq!(of(&png[..14]), None);
        let jpeg = jpeg(10, 10, 0);
        assert_eq!(of(&jpeg[..12]), None);
        // A JPEG that is all markers with no size in it.
        let mut loops = vec![0xFF, 0xD8, 0xFF];
        loops.extend(std::iter::repeat_n(0xFF, 5000));
        assert_eq!(of(&loops), None);
        // A zero size is no size.
        assert_eq!(of(&png_zero()), None);
        // Random bytes behind a PNG signature.
        let mut junk = b"\x89PNG\r\n\x1a\n".to_vec();
        junk.extend(std::iter::repeat_n(0xAB, 64));
        let _ = of(&junk);
    }

    fn png_zero() -> Vec<u8> {
        png(0, 0)
    }

    #[test]
    fn reading_stops_at_the_bound() {
        let mut r = Bounded::new(Cursor::new(vec![7u8; 100]), 10);
        let mut all = Vec::new();
        r.read_to_end(&mut all).unwrap();
        assert_eq!(all.len(), 10);
        assert!(r.seek(SeekFrom::Start(11)).is_err());
        assert_eq!(r.seek(SeekFrom::Start(4)).unwrap(), 4);
        assert!(r.seek(SeekFrom::Current(7)).is_err());
        assert!(r.seek(SeekFrom::End(-1)).is_err());
    }

    #[test]
    fn only_extensions_with_a_size_in_the_header_are_probed() {
        for name in [
            "a.JPG", "a.jpeg", "b.png", "c.gif", "d.webp", "e.heic", "f.avif",
        ] {
            assert!(has_size_in_header(name), "{name}");
        }
        for name in [
            "a.txt", "a.svg", "a.nef", "a.dng", "a.mp4", "png", ".png", "a.",
        ] {
            assert!(!has_size_in_header(name), "{name}");
        }
    }

    #[test]
    fn a_file_on_disk_is_read_and_a_folder_or_missing_file_is_not() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("a.png");
        std::fs::write(&f, png(12, 34)).unwrap();
        assert_eq!(dimensions(&f), Some((12, 34)));
        assert_eq!(dimensions(dir.path()), None);
        assert_eq!(dimensions(&dir.path().join("missing.png")), None);
        let text = dir.path().join("b.png");
        std::fs::write(&text, b"not an image").unwrap();
        assert_eq!(dimensions(&text), None);
    }

    // Unix only: named pipes in the file system (mkfifo) are a Unix thing.
    #[cfg(unix)]
    #[test]
    fn a_pipe_in_place_of_the_file_does_not_block() {
        let dir = tempfile::tempdir().unwrap();
        let fifo = dir.path().join("p.png");
        let path = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        // SAFETY: `path` is a valid NUL-terminated string for the call.
        assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
        assert_eq!(dimensions(&fifo), None);
    }
}
