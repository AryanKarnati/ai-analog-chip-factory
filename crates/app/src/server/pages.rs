//! The static pages: the dashboard and the blueprint's website. And the answer that sends a file (`file_answer`).

use super::{Refusal, Reply};
use axum::Router;
use axum::body::Body;
use axum::extract::Path;
use axum::http::header::{CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_TYPE, HOST, LOCATION};
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use factory_core::util;
use futures_core::Stream;
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path as FsPath, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use tokio::task::JoinHandle;

/// A file up to this size is answered in one go. A larger one is sent in pieces, so that a slow browser holds no memory and
/// no thread.
const WHOLE: u64 = 256 << 10;
const PIECE: u64 = 256 << 10;

/// GET /, /live/graph.html, /blueprint/, /web/{*path}, /blueprint-src/{*path}
pub fn routes() -> Router<Arc<super::App>> {
    Router::new()
        .route("/", get(index))
        .route("/live/graph.html", get(live_graph))
        .route("/blueprint/", get(blueprint_index))
        .route("/web/{*path}", get(web_file))
        .route("/blueprint-src/{*path}", get(blueprint_file))
        .route("/blueprint", get(slash_redirect))
        .route("/web", get(slash_redirect))
        .route("/blueprint-src", get(slash_redirect))
}

/// Python's redirect for an address that lacks the slash of a folder: 307 to the same address with the slash, on this host.
async fn slash_redirect(uri: Uri, headers: HeaderMap) -> Response {
    let host = headers.get(HOST).and_then(|h| h.to_str().ok()).unwrap_or("testserver");
    let query = uri.query().map(|q| format!("?{q}")).unwrap_or_default();
    let location = format!("http://{host}{}/{query}", uri.path());
    (StatusCode::TEMPORARY_REDIRECT, [(LOCATION, location)]).into_response()
}

async fn index() -> Response {
    send_static(|| Some(util::repo_root().join("web/index.html"))).await
}

async fn live_graph() -> Response {
    send_static(|| Some(util::repo_root().join("web/graph.html"))).await
}

async fn blueprint_index() -> Response {
    send_static(|| Some(util::repo_root().join("parallel/index.html"))).await
}

async fn web_file(Path(path): Path<String>) -> Response {
    send_static(move || inside(&util::repo_root().join("web"), &path)).await
}

async fn blueprint_file(Path(path): Path<String>) -> Response {
    send_static(move || inside(&util::repo_root().join("parallel/src"), &path)).await
}

/// The file a static address names, when it is a file inside `folder` once every link is followed. Anything else is None.
fn inside(folder: &FsPath, rel: &str) -> Option<PathBuf> {
    let base = util::realpath(folder);
    let target = util::realpath(&folder.join(rel));
    (target != base && target.starts_with(&base) && target.is_file()).then_some(target)
}

/// Answers a static page with no caching, so that a new version of the site is seen at once. No file: a plain 404, as Starlette.
async fn send_static(find: impl FnOnce() -> Option<PathBuf> + Send + 'static) -> Response {
    let answer = tokio::task::spawn_blocking(move || match find() {
        Some(path) => file_answer(&path, None).unwrap_or_else(IntoResponse::into_response),
        None => (StatusCode::NOT_FOUND, "Not Found").into_response(),
    })
    .await;
    let mut response = answer.unwrap_or_else(|_| {
        Refusal::new(500, "The factory hit an error while it worked on this.").into_response()
    });
    response.headers_mut().insert(CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    response
}

/// A file as an answer: its bytes and its content type. With `save_as`, the browser saves it under that name instead of
/// showing it. Also used for the files of an order and for the bundle.
pub fn file_answer(path: &FsPath, save_as: Option<&str>) -> Reply<Response> {
    let file = File::open(path)?;
    let size = file.metadata()?.len();
    let mut content_type = content_type_of(path).to_string();
    if content_type.starts_with("text/") {
        content_type.push_str("; charset=utf-8");
    }
    let mut builder = Response::builder().header(CONTENT_TYPE, content_type).header(CONTENT_LENGTH, size);
    if let Some(name) = save_as {
        builder = builder.header(CONTENT_DISPOSITION, disposition(name));
    }
    let body = if size > WHOLE {
        Body::from_stream(Pieces::new(file, size))
    } else {
        let mut bytes = Vec::with_capacity(size as usize);
        file.take(size).read_to_end(&mut bytes)?;
        if bytes.len() as u64 != size {
            return Err(Refusal::new(500, "The file changed while it was sent."));
        }
        Body::from(bytes)
    };
    builder.body(body).map_err(|_| Refusal::new(500, "The factory could not send this file."))
}

/// The pieces of a file, one read at a time: the next piece is read only when the browser has taken the last one. While a
/// browser is slow no thread waits for it, and one piece is all that is held.
struct Pieces {
    file: Option<File>,
    reading: Option<JoinHandle<(Option<File>, io::Result<Vec<u8>>)>>,
    left: u64,
}

impl Pieces {
    fn new(file: File, size: u64) -> Pieces {
        Pieces { file: Some(file), reading: None, left: size }
    }
}

impl Stream for Pieces {
    type Item = io::Result<Vec<u8>>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        loop {
            if let Some(reading) = this.reading.as_mut() {
                let (file, result) = match Pin::new(reading).poll(cx) {
                    Poll::Pending => return Poll::Pending,
                    Poll::Ready(Ok(done)) => done,
                    Poll::Ready(Err(_)) => (None, Err(io::Error::other("the file could not be read"))),
                };
                this.reading = None;
                return Poll::Ready(Some(match result {
                    Ok(bytes) if !bytes.is_empty() => {
                        this.left -= bytes.len() as u64;
                        this.file = file;
                        Ok(bytes)
                    }
                    Ok(_) => Err(io::Error::new(io::ErrorKind::UnexpectedEof, "the file got shorter while it was sent")),
                    Err(e) => Err(e),
                }));
            }
            if this.left == 0 {
                return Poll::Ready(None);
            }
            let Some(mut file) = this.file.take() else { return Poll::Ready(None) };
            let want = this.left.min(PIECE) as usize;
            this.reading = Some(tokio::task::spawn_blocking(move || {
                let mut piece = vec![0; want];
                let result = file.read(&mut piece).map(|n| {
                    piece.truncate(n);
                    piece
                });
                (Some(file), result)
            }));
        }
    }
}

/// The content type Python's `mimetypes` gives for the file's name. A file it does not know is sent as bytes
/// (`application/octet-stream`), so that a browser saves it rather than shows it, except the text files of the factory's tools
/// (netlists, logs, HDL), which are text. An encoding suffix (.gz, .bz2, .xz, .br) is looked past: "a.tar.gz" is a tar.
fn content_type_of(path: &FsPath) -> &'static str {
    let name = path.file_name().map(|n| n.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    let inner = ["gz", "bz2", "xz", "br"]
        .iter()
        .find_map(|enc| name.strip_suffix(&format!(".{enc}")))
        .unwrap_or(&name);
    let suffix = FsPath::new(inner).extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_default();
    match suffix.as_str() {
        "htm" | "html" => "text/html",
        "xhtml" => "application/xhtml+xml",
        "xml" => "application/xml",
        "css" => "text/css",
        "js" | "mjs" => "text/javascript",
        "json" => "application/json",
        "yaml" => "application/yaml",
        "md" => "text/markdown",
        "csv" => "text/csv",
        "tsv" => "text/tab-separated-values",
        "py" => "text/x-python",
        "c" => "text/x-csrc",
        "h" => "text/x-chdr",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "ico" => "image/vnd.microsoft.icon",
        "pdf" => "application/pdf",
        "oas" => "application/vnd.fujitsu.oasys",
        "zip" => "application/zip",
        "tar" => "application/x-tar",
        "pt" => "application/vnd.snesdev-page-table",
        "bin" => "application/octet-stream",
        "wasm" => "application/wasm",
        "mp4" => "video/mp4",
        "woff2" => "font/woff2",
        "sh" => "text/x-sh",
        "tex" => "text/x-tex",
        "rst" => "text/prs.fallenstein.rst",
        "jsonld" => "application/ld+json",
        "txt" | "log" | "sp" | "cir" | "spice" | "v" | "sv" | "toml" | "jsonl" | "lef" | "def" | "lib" => "text/plain",
        _ => "application/octet-stream",
    }
}

/// `attachment; filename="name"`, or with the name percent-encoded when it holds anything but plain characters (as Starlette).
fn disposition(name: &str) -> String {
    let plain = name.bytes().all(|b| b.is_ascii_alphanumeric() || b"_.-~/".contains(&b));
    if plain {
        format!("attachment; filename=\"{name}\"")
    } else {
        format!("attachment; filename*=utf-8''{}", percent_encode(name))
    }
}

fn percent_encode(text: &str) -> String {
    let mut out = String::new();
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || b"_.-~/".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
#[path = "pages_tests.rs"]
mod tests;
