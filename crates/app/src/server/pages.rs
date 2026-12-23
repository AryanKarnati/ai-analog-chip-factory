//! The static pages: the dashboard and the blueprint's website. And the answer that sends a file (`file_answer`).

use super::{Refusal, Reply};
use axum::Router;
use axum::http::header::{CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_TYPE};
use axum::http::{HeaderValue, StatusCode};
use axum::body::Body;
use axum::extract::Path;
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
use tokio::sync::mpsc;

/// A file larger than this is sent in pieces: a bundle can be hundreds of megabytes, and this computer's memory is for the
/// agents.
const WHOLE: u64 = 8 << 20;
const PIECE: usize = 256 << 10;

/// GET /, /live/graph.html, /blueprint/, /web/{*path}, /blueprint-src/{*path}
pub fn routes() -> Router<Arc<super::App>> {
    Router::new()
        .route("/", get(index))
        .route("/live/graph.html", get(live_graph))
        .route("/blueprint/", get(blueprint_index))
        .route("/web/{*path}", get(web_file))
        .route("/blueprint-src/{*path}", get(blueprint_file))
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
    let mut file = File::open(path)?;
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
        Body::from_stream(pieces(file))
    } else {
        let mut bytes = Vec::with_capacity(size as usize);
        file.read_to_end(&mut bytes)?;
        Body::from(bytes)
    };
    builder.body(body).map_err(|_| Refusal::new(500, "The factory could not send this file."))
}

/// The pieces of a file, read on a thread of their own as the browser takes them.
struct Pieces(mpsc::Receiver<io::Result<Vec<u8>>>);

impl Stream for Pieces {
    type Item = io::Result<Vec<u8>>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.0.poll_recv(cx)
    }
}

fn pieces(mut file: File) -> Pieces {
    let (give, take) = mpsc::channel(4);
    tokio::task::spawn_blocking(move || {
        loop {
            let mut piece = vec![0; PIECE];
            let read = file.read(&mut piece).map(|n| {
                piece.truncate(n);
                piece
            });
            let last = read.as_ref().map_or(true, Vec::is_empty);
            if give.blocking_send(read).is_err() || last {
                return;
            }
        }
    });
    Pieces(take)
}

/// The content type Python's `mimetypes` gives for the suffixes the factory uses. What it does not know is text, as Starlette
/// answers it.
fn content_type_of(path: &FsPath) -> &'static str {
    let suffix = path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    match suffix.as_str() {
        "html" | "htm" => "text/html",
        "xhtml" => "application/xhtml+xml",
        "css" => "text/css",
        "js" | "mjs" => "text/javascript",
        "json" => "application/json",
        "md" => "text/markdown",
        "csv" => "text/csv",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "pdf" => "application/pdf",
        "xml" => "application/xml",
        "zip" => "application/zip",
        "py" => "text/x-python",
        _ => "text/plain",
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
