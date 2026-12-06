//! First-page PDF thumbnails with pdfium.
//!
//! pdfium is a C++ library, so it never runs inside the hub process: the hub
//! starts itself as `keepnet-hub preview-worker ...` under the converter
//! limits, the worker loads `libpdfium.so` at runtime (pdfium-render) and
//! renders, and a hostile PDF can at worst crash the worker.
//!
//! Worker command line (everything else is an error, exit code 2):
//!
//! ```text
//! preview-worker pdfium-probe --lib <libpdfium.so>
//! preview-worker pdf-thumb --lib <libpdfium.so> --in <file.pdf> --out <thumb.jpg> --px <n>
//! ```

use super::PreviewConfig;
use super::process::{self, Limits, ToolError};
use super::tools::{self, Tool, Tools};
use crate::error::{ApiErr, ApiResult};
use keepnet_proto::ErrorCode;
use keepnet_proto::api::ToolStatus;
use std::path::{Path, PathBuf};

/// JPEG quality of PDF thumbnails.
const JPEG_QUALITY: u8 = 80;
/// Most pixels the worker will ask pdfium to render along one edge.
const MAX_PX: u32 = 4096;

/// Where `libpdfium.so` is looked for when `previews.pdfium_lib` is not set.
/// (When it is set, only that path is tried: a wrong setting is reported, not
/// silently replaced by some other copy of the library.)
fn default_lib_paths() -> Vec<PathBuf> {
    let mut paths = vec![
        PathBuf::from("/usr/lib/libpdfium.so"),
        PathBuf::from("/usr/local/lib/libpdfium.so"),
        PathBuf::from("/opt/pdfium/lib/libpdfium.so"),
    ];
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        paths.push(dir.join("libpdfium.so"));
    }
    paths
}

/// Finds libpdfium (`cfg.pdfium_lib` when set, and only there; else the
/// usual places) and checks it loads by running the worker's probe.
pub async fn detect(cfg: &PreviewConfig) -> (Option<Tool>, ToolStatus) {
    let candidates: Vec<PathBuf> = match &cfg.pdfium_lib {
        Some(p) => vec![p.clone()],
        None => default_lib_paths(),
    };

    let mut last_problem: Option<String> = None;
    for lib in candidates {
        if !lib.is_file() {
            continue;
        }
        match probe(cfg, &lib).await {
            Ok(()) => {
                let tool = Tool {
                    program: lib,
                    version: None,
                };
                let status = tools::found("pdfium", &tool);
                return (Some(tool), status);
            }
            Err(e) => {
                last_problem = Some(format!("{} doesn't work: {e}", lib.display()));
            }
        }
    }
    let why = last_problem.unwrap_or_else(|| match &cfg.pdfium_lib {
        Some(p) => format!("{} not found", p.display()),
        None => {
            "libpdfium.so not found (set previews.pdfium_lib or KEEPNET_PDFIUM_LIB)".to_string()
        }
    });
    (None, tools::missing("pdfium", why))
}

async fn probe(cfg: &PreviewConfig, lib: &Path) -> Result<(), ToolError> {
    let exe = cfg.worker_exe().map_err(|e| ToolError::Io {
        tool: "preview-worker".into(),
        source: e,
    })?;
    let mut cmd = process::command(exe);
    cmd.arg("preview-worker")
        .arg("pdfium-probe")
        .arg("--lib")
        .arg(lib);
    process::run(cmd, &Limits::converter(cfg)).await.map(|_| ())
}

/// Renders page 1 of the PDF at `input` to a thumbnail with longest edge
/// `px` at `out`, in a worker subprocess. Returns the MIME type.
pub async fn thumbnail(
    cfg: &PreviewConfig,
    tools: &Tools,
    input: &Path,
    px: u32,
    out: &Path,
) -> ApiResult<&'static str> {
    let Some(lib) = tools.pdfium.as_ref() else {
        return Err(ToolError::Missing("pdfium".into()).into());
    };
    let exe = cfg.worker_exe().map_err(ApiErr::internal)?;
    let mut cmd = process::command(exe);
    cmd.arg("preview-worker")
        .arg("pdf-thumb")
        .arg("--lib")
        .arg(&lib.program)
        .arg("--in")
        .arg(input)
        .arg("--out")
        .arg(out)
        .arg("--px")
        .arg(px.to_string());
    process::run(cmd, &Limits::converter(cfg)).await?;
    match std::fs::metadata(out) {
        Ok(m) if m.len() > 0 => Ok("image/jpeg"),
        _ => Err(ApiErr::new(
            ErrorCode::Io,
            "couldn't make a preview of this file",
        )),
    }
}

// --- the worker ------------------------------------------------------------

/// A one-page PDF, to prove a library renders (used by `pdfium-probe`).
const PROBE_PDF: &[u8] = b"%PDF-1.1\n\
1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj\n\
2 0 obj<</Type/Pages/Kids[3 0 R]/Count 1>>endobj\n\
3 0 obj<</Type/Page/Parent 2 0 R/MediaBox[0 0 72 72]>>endobj\n\
trailer<</Root 1 0 R/Size 4>>\n%%EOF\n";

struct WorkerArgs {
    lib: PathBuf,
    input: Option<PathBuf>,
    out: Option<PathBuf>,
    px: u32,
}

fn parse_args(args: &[String]) -> Result<WorkerArgs, String> {
    let mut parsed = WorkerArgs {
        lib: PathBuf::new(),
        input: None,
        out: None,
        px: 320,
    };
    let mut have_lib = false;
    let mut it = args.iter();
    while let Some(flag) = it.next() {
        let mut value = || {
            it.next()
                .ok_or_else(|| format!("{flag} needs a value"))
                .cloned()
        };
        match flag.as_str() {
            "--lib" => {
                parsed.lib = PathBuf::from(value()?);
                have_lib = true;
            }
            "--in" => parsed.input = Some(PathBuf::from(value()?)),
            "--out" => parsed.out = Some(PathBuf::from(value()?)),
            "--px" => {
                parsed.px = value()?
                    .parse()
                    .map_err(|_| "--px must be a number".to_string())?;
            }
            other => return Err(format!("unknown argument {other}")),
        }
    }
    if !have_lib {
        return Err("--lib is required".into());
    }
    Ok(parsed)
}

/// Entry point of `keepnet-hub preview-worker <args>` (called from main
/// before any other setup). Returns the process exit code.
pub fn worker_main(args: &[String]) -> i32 {
    let Some((command, rest)) = args.split_first() else {
        eprintln!("usage: preview-worker pdfium-probe|pdf-thumb ...");
        return 2;
    };
    let parsed = match parse_args(rest) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("preview-worker: {e}");
            return 2;
        }
    };
    let result = match command.as_str() {
        "pdfium-probe" => run_probe(&parsed),
        "pdf-thumb" => run_thumb(&parsed),
        other => Err(format!("unknown command {other}")),
    };
    match result {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("preview-worker: {e}");
            1
        }
    }
}

fn load(lib: &Path) -> Result<pdfium_render::prelude::Pdfium, String> {
    use pdfium_render::prelude::Pdfium;
    let bindings =
        Pdfium::bind_to_library(lib).map_err(|e| format!("loading {}: {e}", lib.display()))?;
    Ok(Pdfium::new(bindings))
}

fn run_probe(a: &WorkerArgs) -> Result<(), String> {
    let pdfium = load(&a.lib)?;
    render_first_page(&pdfium, PdfSource::Bytes(PROBE_PDF), 16).map(|_| ())
}

fn run_thumb(a: &WorkerArgs) -> Result<(), String> {
    let (Some(input), Some(out)) = (&a.input, &a.out) else {
        return Err("--in and --out are required".into());
    };
    let pdfium = load(&a.lib)?;
    let img = render_first_page(&pdfium, PdfSource::File(input), a.px)?;
    let encoder = jpeg_encoder::Encoder::new_file(out, JPEG_QUALITY)
        .map_err(|e| format!("writing {}: {e}", out.display()))?;
    encoder
        .encode(
            &img.rgba,
            img.width,
            img.height,
            jpeg_encoder::ColorType::Rgba,
        )
        .map_err(|e| format!("encoding the thumbnail: {e}"))
}

enum PdfSource<'a> {
    File(&'a Path),
    Bytes(&'a [u8]),
}

struct Rendered {
    rgba: Vec<u8>,
    width: u16,
    height: u16,
}

/// Page 1 on a white background, scaled to fit `px` by `px`.
fn render_first_page(
    pdfium: &pdfium_render::prelude::Pdfium,
    source: PdfSource<'_>,
    px: u32,
) -> Result<Rendered, String> {
    use pdfium_render::prelude::{PdfColor, PdfRenderConfig};
    let doc = match source {
        PdfSource::File(p) => pdfium.load_pdf_from_file(p, None),
        PdfSource::Bytes(b) => pdfium.load_pdf_from_byte_slice(b, None),
    }
    .map_err(|e| format!("opening the PDF: {e}"))?;
    let page = doc
        .pages()
        .first()
        .map_err(|e| format!("the PDF has no first page: {e}"))?;
    let (pw, ph) = (page.width().value, page.height().value);
    if !(pw.is_finite() && ph.is_finite() && pw > 0.0 && ph > 0.0) {
        return Err("the first page has no size".into());
    }
    let px = px.clamp(1, MAX_PX) as f32;
    let scale = px / pw.max(ph);
    let width = ((pw * scale).round() as i32).clamp(1, MAX_PX as i32);
    let height = ((ph * scale).round() as i32).clamp(1, MAX_PX as i32);
    let config = PdfRenderConfig::new()
        .set_target_size(width, height)
        .set_clear_color(PdfColor::WHITE)
        .render_form_data(false);
    let bitmap = page
        .render_with_config(&config)
        .map_err(|e| format!("rendering the first page: {e}"))?;
    Ok(Rendered {
        rgba: bitmap.as_rgba_bytes(),
        width: u16::try_from(bitmap.width()).map_err(|_| "page too wide".to_string())?,
        height: u16::try_from(bitmap.height()).map_err(|_| "page too tall".to_string())?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn parses_worker_arguments() {
        let a = parse_args(&args(&[
            "--lib",
            "/x/libpdfium.so",
            "--in",
            "a.pdf",
            "--out",
            "a.jpg",
            "--px",
            "200",
        ]))
        .unwrap();
        assert_eq!(a.lib, PathBuf::from("/x/libpdfium.so"));
        assert_eq!(a.px, 200);
        assert!(parse_args(&args(&["--in", "a.pdf"])).is_err());
        assert!(parse_args(&args(&["--lib", "x", "--px", "big"])).is_err());
        assert!(parse_args(&args(&["--lib", "x", "--nope"])).is_err());
    }

    #[test]
    fn worker_rejects_bad_usage() {
        assert_eq!(worker_main(&[]), 2);
        assert_eq!(worker_main(&args(&["pdfium-probe"])), 2);
        assert_eq!(
            worker_main(&args(&["pdfium-probe", "--lib", "/no/such/libpdfium.so"])),
            1
        );
        assert_eq!(worker_main(&args(&["mystery", "--lib", "x"])), 1);
    }
}
