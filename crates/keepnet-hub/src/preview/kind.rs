//! Which preview a file gets, decided by its name (and, for names that say
//! nothing, by sniffing its first bytes).

use keepnet_proto::api::PreviewKind;

/// What a thumbnail is made from, and with which tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ThumbSource {
    /// JPEG, PNG, GIF, WebP, AVIF: vips.
    Image,
    /// HEIC/HEIF: vips with libheif.
    Heic,
    /// Camera RAW: ImageMagick with libraw.
    Raw,
    /// TIFF: vips.
    Tiff,
    /// PSD: ImageMagick.
    Psd,
    /// BMP: ImageMagick's `bmp` coder (libvips has no BMP loader).
    Bmp,
    /// A video poster frame: ffmpeg.
    Video,
    /// Embedded cover art: ffmpeg.
    Audio,
    /// First page: pdfium.
    Pdf,
}

/// Images the browser shows as they are and vips thumbnails.
const IMAGE: &[&str] = &["jpg", "jpeg", "jpe", "jfif", "png", "gif", "webp", "avif"];
/// Images the browser shows as they are but no tool here thumbnails: SVG
/// (the loaders that read it are blocked on purpose, and it is never
/// rasterized) and ICO.
const IMAGE_NO_THUMB: &[&str] = &["svg", "ico"];
/// Images the browser shows as they are and ImageMagick thumbnails.
const BMP: &[&str] = &["bmp"];
const HEIC: &[&str] = &["heic", "heif", "hif"];
const TIFF: &[&str] = &["tif", "tiff"];
const PSD: &[&str] = &["psd", "psb"];
/// Camera RAW formats ImageMagick's libraw coder reads.
const RAW: &[&str] = &[
    "3fr", "arw", "cr2", "cr3", "crw", "dcr", "dng", "erf", "iiq", "k25", "kdc", "mef", "mos",
    "mrw", "nef", "nrw", "orf", "pef", "raf", "rmf", "rw2", "sr2", "srf", "srw",
];
/// `ts` is TypeScript here, not MPEG transport streams; `mts` and `m2ts`
/// (camcorder video) are video.
const VIDEO: &[&str] = &[
    "mp4", "m4v", "mov", "mkv", "webm", "avi", "wmv", "flv", "f4v", "mpg", "mpeg", "mpe", "m2ts",
    "mts", "3gp", "3g2", "ogv", "vob", "divx", "asf", "rm", "rmvb", "mxf",
];
const AUDIO: &[&str] = &[
    "mp3", "m4a", "m4b", "aac", "flac", "wav", "wave", "ogg", "oga", "opus", "wma", "aiff", "aif",
    "aifc", "ape", "mka", "weba", "alac", "wv", "mpc", "amr", "mid", "midi",
];
const PDF: &[&str] = &["pdf"];
const OFFICE: &[&str] = &[
    "doc", "docx", "docm", "dot", "dotx", "odt", "ott", "rtf", "xls", "xlsx", "xlsm", "ods", "ots",
    "ppt", "pptx", "pps", "ppsx", "odp", "otp", "odg",
];
const MARKDOWN: &[&str] = &["md", "markdown", "mdown", "mkd", "mkdn", "mdx"];
const TEXT: &[&str] = &[
    // Plain text and data
    "txt",
    "text",
    "log",
    "csv",
    "tsv",
    "json",
    "jsonc",
    "json5",
    "jsonl",
    "ndjson",
    "yaml",
    "yml",
    "toml",
    "ini",
    "cfg",
    "conf",
    "config",
    "properties",
    "env",
    "xml",
    "xsl",
    "xslt",
    "xsd",
    "plist",
    "rss",
    "atom",
    "ics",
    "vcf",
    "nfo",
    "srt",
    "vtt",
    "ass",
    "ssa",
    "sub",
    "lrc",
    "diff",
    "patch",
    "lock",
    "sum",
    "mod",
    "map",
    // Web
    "html",
    "htm",
    "xhtml",
    "css",
    "scss",
    "sass",
    "less",
    "styl",
    "js",
    "mjs",
    "cjs",
    "jsx",
    "ts",
    "tsx",
    "cts",
    "vue",
    "svelte",
    "astro",
    "ejs",
    "hbs",
    "pug",
    "twig",
    "liquid",
    // Languages
    "py",
    "pyi",
    "pyw",
    "ipynb",
    "rb",
    "erb",
    "rs",
    "go",
    "java",
    "kt",
    "kts",
    "scala",
    "sbt",
    "groovy",
    "gradle",
    "swift",
    "m",
    "mm",
    "c",
    "h",
    "cc",
    "cpp",
    "cxx",
    "hpp",
    "hh",
    "hxx",
    "inl",
    "cs",
    "csx",
    "fs",
    "fsx",
    "vb",
    "php",
    "phtml",
    "pl",
    "pm",
    "t",
    "lua",
    "r",
    "rmd",
    "jl",
    "dart",
    "ex",
    "exs",
    "erl",
    "hrl",
    "hs",
    "lhs",
    "elm",
    "clj",
    "cljs",
    "cljc",
    "edn",
    "lisp",
    "el",
    "scm",
    "rkt",
    "ml",
    "mli",
    "nim",
    "zig",
    "v",
    "sv",
    "svh",
    "vhd",
    "vhdl",
    "asm",
    "s",
    "d",
    "pas",
    "pp",
    "f",
    "f90",
    "for",
    "cob",
    "cbl",
    "sol",
    "wgsl",
    "glsl",
    "vert",
    "frag",
    "hlsl",
    "gd",
    "tcl",
    "awk",
    "sed",
    "cr",
    "odin",
    "mojo",
    "purs",
    "re",
    "res",
    // Shell and build
    "sh",
    "bash",
    "zsh",
    "fish",
    "ksh",
    "ps1",
    "psm1",
    "psd1",
    "bat",
    "cmd",
    "mk",
    "mak",
    "cmake",
    "make",
    "ninja",
    "bazel",
    "bzl",
    "dockerfile",
    "containerfile",
    "tf",
    "tfvars",
    "hcl",
    "nix",
    "just",
    "sql",
    "psql",
    "graphql",
    "gql",
    "proto",
    "thrift",
    "capnp",
    "prisma",
    // Writing
    "tex",
    "latex",
    "bib",
    "cls",
    "sty",
    "rst",
    "adoc",
    "asciidoc",
    "org",
    "pod",
    "wiki",
    // Dotfile "extensions" (`.gitignore` has the name `gitignore` here)
    "gitignore",
    "gitattributes",
    "gitmodules",
    "editorconfig",
    "npmrc",
    "nvmrc",
    "prettierrc",
    "eslintrc",
    "babelrc",
    "dockerignore",
    "bashrc",
    "zshrc",
    "profile",
    "vimrc",
    "htaccess",
    "mailmap",
    "env_example",
];

/// Names with no extension that are text (compared in lower case).
const TEXT_NAMES: &[&str] = &[
    "readme",
    "license",
    "licence",
    "copying",
    "copyright",
    "changelog",
    "changes",
    "history",
    "authors",
    "contributors",
    "maintainers",
    "credits",
    "notice",
    "todo",
    "install",
    "news",
    "version",
    "patents",
    "codeowners",
    "makefile",
    "gnumakefile",
    "dockerfile",
    "containerfile",
    "procfile",
    "gemfile",
    "rakefile",
    "vagrantfile",
    "jenkinsfile",
    "brewfile",
    "justfile",
    "podfile",
    "fastfile",
    "caddyfile",
    "pipfile",
    "berksfile",
    "guardfile",
    "capfile",
    "snakefile",
    "tiltfile",
    "cmakelists",
    "meson.build",
    "build",
    "workspace",
    "hosts",
    "fstab",
    "crontab",
    "passwd",
    "group",
    "shadow.example",
    "exports",
    "resolv.conf",
    "sudoers",
];

/// Extensions of files that are never text, so the content isn't sniffed.
const KNOWN_BINARY: &[&str] = &[
    "zip", "7z", "rar", "gz", "tgz", "bz2", "xz", "zst", "lz4", "tar", "iso", "img", "dmg", "exe",
    "dll", "so", "dylib", "bin", "o", "a", "class", "jar", "war", "pyc", "wasm", "apk", "ipa",
    "deb", "rpm", "msi", "pkg", "db", "sqlite", "sqlite3", "mdb", "ttf", "otf", "woff", "woff2",
    "eot", "dat", "pak", "vmdk", "vdi", "qcow2", "epub", "mobi", "azw3", "key", "pages", "numbers",
    "psd", "ai", "indd", "sketch", "fig", "blend", "fbx", "obj", "stl", "dwg", "cab", "torrent",
    "lnk", "swf",
];

/// The lower-case extension of a file name, without the dot. A leading dot
/// alone (`.gitignore`) is a name, not an extension, so `.gitignore` has
/// the extension `gitignore` and `archive.tar.gz` has `gz`.
pub fn extension(name: &str) -> Option<String> {
    let (_, ext) = name.rsplit_once('.')?;
    if ext.is_empty() || ext.len() > 16 || ext.contains(char::is_whitespace) {
        return None;
    }
    Some(ext.to_ascii_lowercase())
}

fn in_list(list: &[&str], ext: &str) -> bool {
    list.contains(&ext)
}

fn is_text_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if TEXT_NAMES.contains(&lower.as_str()) {
        return true;
    }
    // Dockerfile.dev, Makefile.am, .env.local, README.rst-style leftovers.
    if lower.starts_with("dockerfile.")
        || lower.starts_with("containerfile.")
        || lower.starts_with("makefile.")
        || lower.starts_with(".env.")
        || lower.starts_with("readme.")
        || lower.starts_with("license.")
        || lower.starts_with("changelog.")
    {
        return true;
    }
    false
}

/// The preview kind for a file name (case-insensitive extension, plus
/// well-known extensionless names like `README`, `Makefile`, `Dockerfile`).
/// Unknown names are `None`; the info endpoint may then sniff the content.
pub fn classify(name: &str) -> PreviewKind {
    if let Some(ext) = extension(name) {
        let e = ext.as_str();
        if in_list(IMAGE, e) || in_list(BMP, e) || in_list(IMAGE_NO_THUMB, e) {
            return PreviewKind::Image;
        }
        if in_list(HEIC, e) || in_list(TIFF, e) || in_list(PSD, e) || in_list(RAW, e) {
            return PreviewKind::ConvertedImage;
        }
        if in_list(VIDEO, e) {
            return PreviewKind::Video;
        }
        if in_list(AUDIO, e) {
            return PreviewKind::Audio;
        }
        if in_list(PDF, e) {
            return PreviewKind::Pdf;
        }
        if in_list(OFFICE, e) {
            return PreviewKind::Office;
        }
        if in_list(MARKDOWN, e) {
            return PreviewKind::Markdown;
        }
        if in_list(TEXT, e) {
            return PreviewKind::Text;
        }
    }
    if is_text_name(name) {
        return PreviewKind::Text;
    }
    PreviewKind::None
}

/// Where a thumbnail for this name would come from, if anywhere (ignores
/// which tools are installed).
pub fn thumb_source(name: &str) -> Option<ThumbSource> {
    let ext = extension(name)?;
    let e = ext.as_str();
    Some(if in_list(IMAGE, e) {
        ThumbSource::Image
    } else if in_list(HEIC, e) {
        ThumbSource::Heic
    } else if in_list(TIFF, e) {
        ThumbSource::Tiff
    } else if in_list(RAW, e) {
        ThumbSource::Raw
    } else if in_list(PSD, e) {
        ThumbSource::Psd
    } else if in_list(BMP, e) {
        ThumbSource::Bmp
    } else if in_list(VIDEO, e) {
        ThumbSource::Video
    } else if in_list(AUDIO, e) {
        ThumbSource::Audio
    } else if in_list(PDF, e) {
        ThumbSource::Pdf
    } else {
        return None;
    })
}

/// The extensions (lower case, no dot) that have this thumbnail source.
pub fn source_extensions(src: ThumbSource) -> Vec<&'static str> {
    match src {
        ThumbSource::Image => IMAGE.to_vec(),
        ThumbSource::Heic => HEIC.to_vec(),
        ThumbSource::Tiff => TIFF.to_vec(),
        ThumbSource::Raw => RAW.to_vec(),
        ThumbSource::Psd => PSD.to_vec(),
        ThumbSource::Bmp => BMP.to_vec(),
        ThumbSource::Video => VIDEO.to_vec(),
        ThumbSource::Audio => AUDIO.to_vec(),
        ThumbSource::Pdf => PDF.to_vec(),
    }
}

/// True for names whose extension says "binary", so sniffing is pointless.
pub fn is_known_binary(name: &str) -> bool {
    extension(name).is_some_and(|e| in_list(KNOWN_BINARY, &e))
}

/// True when the first bytes of a file look like text (valid UTF-8 apart
/// from a possibly cut-off last character, no NUL bytes, no stray control
/// characters).
pub fn looks_like_text(head: &[u8]) -> bool {
    let head = head.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(head);
    if head
        .iter()
        .any(|&b| b == 0 || (b < 0x20 && !matches!(b, b'\t' | b'\n' | b'\r' | 0x0c | 0x1b | 0x08)))
    {
        return false;
    }
    match std::str::from_utf8(head) {
        Ok(_) => true,
        // `error_len() == None`: the input ended inside a character.
        Err(e) => e.error_len().is_none(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use PreviewKind::*;

    #[test]
    fn classifies_by_extension() {
        let cases = [
            ("a.jpg", Image),
            ("A.JPEG", Image),
            ("a.png", Image),
            ("a.gif", Image),
            ("a.webp", Image),
            ("a.avif", Image),
            ("a.bmp", Image),
            ("a.ico", Image),
            ("a.svg", Image),
            ("a.heic", ConvertedImage),
            ("a.HEIF", ConvertedImage),
            ("a.tif", ConvertedImage),
            ("a.tiff", ConvertedImage),
            ("a.psd", ConvertedImage),
            ("IMG_0001.CR2", ConvertedImage),
            ("a.cr3", ConvertedImage),
            ("a.nef", ConvertedImage),
            ("a.arw", ConvertedImage),
            ("a.dng", ConvertedImage),
            ("a.orf", ConvertedImage),
            ("a.rw2", ConvertedImage),
            ("a.raf", ConvertedImage),
            ("a.pef", ConvertedImage),
            ("a.srw", ConvertedImage),
            ("a.mp4", Video),
            ("a.MKV", Video),
            ("a.mov", Video),
            ("a.webm", Video),
            ("a.avi", Video),
            ("clip.mts", Video),
            ("a.mp3", Audio),
            ("a.flac", Audio),
            ("a.m4a", Audio),
            ("a.ogg", Audio),
            ("a.opus", Audio),
            ("a.wav", Audio),
            ("a.pdf", Pdf),
            ("a.docx", Office),
            ("a.xls", Office),
            ("a.pptx", Office),
            ("a.odt", Office),
            ("a.ods", Office),
            ("a.odp", Office),
            ("a.rtf", Office),
            ("notes.md", Markdown),
            ("NOTES.MARKDOWN", Markdown),
            ("a.txt", Text),
            ("a.log", Text),
            ("a.csv", Text),
            ("a.json", Text),
            ("a.yml", Text),
            ("a.toml", Text),
            ("a.html", Text),
            ("a.css", Text),
            ("a.js", Text),
            ("a.ts", Text),
            ("a.tsx", Text),
            ("a.py", Text),
            ("a.rs", Text),
            ("a.go", Text),
            ("a.java", Text),
            ("a.c", Text),
            ("a.cpp", Text),
            ("a.sh", Text),
            ("a.sql", Text),
            ("a.xml", Text),
            (".gitignore", Text),
            (".env", Text),
            (".env.local", Text),
            ("README", Text),
            ("readme", Text),
            ("README.rst", Text),
            ("LICENSE", Text),
            ("Makefile", Text),
            ("Dockerfile", Text),
            ("Dockerfile.dev", Text),
            ("a.zip", None),
            ("a.exe", None),
            ("archive.tar.gz", None),
            ("noextension", None),
            ("a.unknownext", None),
            ("", None),
            ("trailingdot.", None),
        ];
        for (name, kind) in cases {
            assert_eq!(classify(name), kind, "{name}");
        }
    }

    #[test]
    fn thumbnail_sources() {
        use ThumbSource as T;
        assert_eq!(thumb_source("a.JPG"), Some(T::Image));
        assert_eq!(thumb_source("a.webp"), Some(T::Image));
        assert_eq!(thumb_source("a.heic"), Some(T::Heic));
        assert_eq!(thumb_source("a.tiff"), Some(T::Tiff));
        assert_eq!(thumb_source("a.nef"), Some(T::Raw));
        assert_eq!(thumb_source("a.psd"), Some(T::Psd));
        assert_eq!(thumb_source("a.bmp"), Some(T::Bmp));
        assert_eq!(thumb_source("A.BMP"), Some(T::Bmp));
        assert_eq!(thumb_source("a.mkv"), Some(T::Video));
        assert_eq!(thumb_source("a.mp3"), Some(T::Audio));
        assert_eq!(thumb_source("a.pdf"), Some(T::Pdf));
        // No tool here thumbnails these (SVG is never rasterized), and
        // nothing thumbnails the rest.
        for n in [
            "a.svg", "a.ico", "a.docx", "a.txt", "a.md", "README", "a.zip",
        ] {
            assert_eq!(thumb_source(n), Option::None, "{n}");
        }
    }

    #[test]
    fn every_thumbnail_extension_classifies_as_a_previewable_kind() {
        use ThumbSource as T;
        for src in [
            T::Image,
            T::Heic,
            T::Raw,
            T::Tiff,
            T::Psd,
            T::Bmp,
            T::Video,
            T::Audio,
            T::Pdf,
        ] {
            for ext in source_extensions(src) {
                let name = format!("x.{ext}");
                assert_eq!(thumb_source(&name), Some(src), "{name}");
                assert_ne!(classify(&name), None, "{name}");
            }
        }
    }

    #[test]
    fn extensions() {
        assert_eq!(extension("a.JPG").as_deref(), Some("jpg"));
        assert_eq!(extension("a.tar.gz").as_deref(), Some("gz"));
        assert_eq!(extension(".gitignore").as_deref(), Some("gitignore"));
        assert_eq!(extension("noext"), Option::None);
        assert_eq!(extension("dot."), Option::None);
        assert!(is_known_binary("a.ZIP"));
        assert!(!is_known_binary("a.txt"));
        assert!(!is_known_binary("noext"));
    }

    #[test]
    fn text_sniffing() {
        assert!(looks_like_text(b"hello, world\n"));
        assert!(looks_like_text(b"tabs\tand\r\nlines\n"));
        assert!(looks_like_text(
            "h\u{e9}llo w\u{f6}rld \u{65e5}\u{672c}".as_bytes()
        ));
        assert!(
            looks_like_text(b"\x1b[31mred\x1b[0m"),
            "ANSI escapes are text"
        );
        assert!(looks_like_text(b"\xEF\xBB\xBFwith a BOM"));
        assert!(looks_like_text(b""), "an empty file is trivially text");
        // A character cut off at the end of the sniffed bytes is fine...
        let snow = "a\u{2603}".as_bytes(); // 61 e2 98 83
        assert!(looks_like_text(&snow[..snow.len() - 1]));
        assert!(looks_like_text(&snow[..2]));
        // ...but an invalid byte in the middle is not.
        assert!(!looks_like_text(b"ab\xffcd"));
        assert!(!looks_like_text(b"ab\xe2\x28\xa1cd"));
        assert!(!looks_like_text(b"abc\x00def"));
        assert!(!looks_like_text(&[
            0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0
        ]));
        assert!(!looks_like_text(b"\x01\x02\x03 binary"));
        // UTF-16 text has NUL bytes.
        assert!(!looks_like_text(b"h\x00i\x00"));
    }
}
