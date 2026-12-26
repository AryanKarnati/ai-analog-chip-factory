//! The web server (DESIGN.md §8.2): the JSON API the dashboard calls, and the static pages.
//!
//! `App` holds the factory, its loops and the supervisor. What needs the database, a file or a program is done on a thread of its
//! own (`work`), so that a slow answer never holds up the others. Every "no" is a `Refusal`: a status and one plain sentence,
//! sent as `{"detail": …}`.

mod gate;
mod orders;
mod pages;
mod settings;
mod tasks;
mod transcripts;

#[cfg(test)]
pub(crate) mod testkit;

use crate::factory::Factory;
use crate::loops::{LoopPool, SUPERVISE, Supervisor};
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, FromRequest, Request};
use axum::http::StatusCode;
use axum::http::header::CONTENT_TYPE;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, middleware};
use factory_core::contracts::OrderRow;
use factory_core::util::outlives_terminal;
use factory_core::{Error, py};
use serde_json::{Map, Value, json};
use std::io::Write;
use std::sync::Arc;
use std::time::Duration;
use tokio::signal::unix::{SignalKind, signal};

/// How long the loops may take to end when the factory stops.
const STOP_WITHIN: Duration = Duration::from_secs(10);
/// How long requests that are being answered may take when the factory stops.
const FINISH_WITHIN: Duration = Duration::from_secs(3);
/// The most bytes a request may hold. A larger one is refused with 413.
const BODY_LIMIT: usize = 32 << 20;

pub struct App {
    pub factory: Factory,
    pub pool: Arc<LoopPool>,
    pub supervisor: Supervisor,
    /// names the factory answers to besides this computer's own
    pub(crate) hosts: Vec<String>,
}

impl App {
    pub fn new(factory: Factory, allowed_hosts: &[String]) -> Arc<App> {
        let size = factory.engine.settings().pool_size;
        let pool = LoopPool::new(factory.engine.clone(), factory.guard.clone(), Arc::new(factory.task_loop()), size);
        let supervisor = Supervisor::new(factory.engine.clone(), SUPERVISE);
        Arc::new(App { factory, pool, supervisor, hosts: allowed_hosts.to_vec() })
    }

    /// Before the first request: what an earlier run held goes back to the ready list, this computer is looked at again for the
    /// orders that run (it may have changed while the factory was off), and the loops start.
    pub fn start(&self, loops: bool) -> factory_core::Result<()> {
        self.factory.engine.recover()?;
        for id in self.factory.engine.running_orders()? {
            self.factory.engine.check_own_tools(&id)?;
            self.factory.check_machine_soon(&id);
        }
        if loops {
            self.pool.start();
            self.supervisor.start();
        }
        Ok(())
    }

    /// Stops the supervisor and the loops, with the agents in flight. Nothing an agent started is left behind.
    pub fn stop(&self) {
        self.supervisor.stop(STOP_WITHIN);
        self.pool.stop(STOP_WITHIN);
        self.factory.guard.stop_all();
    }

    pub fn router(self: &Arc<App>) -> Router {
        Router::new()
            .merge(settings::routes())
            .merge(orders::routes())
            .merge(tasks::routes())
            .merge(pages::routes())
            .fallback(|| async { Refusal::new(404, "There is nothing at this address.") })
            .method_not_allowed_fallback(|| async { Refusal::new(405, "Method Not Allowed") })
            .layer(middleware::from_fn_with_state(self.clone(), gate::guard))
            .layer(DefaultBodyLimit::max(BODY_LIMIT))
            .with_state(self.clone())
    }

    /// The order, or a 404 with a sentence.
    pub(crate) fn need_order(&self, id: &str) -> Reply<OrderRow> {
        self.factory.store.get_order(id)?.ok_or_else(|| Refusal::new(404, format!("There is no order named {id}.")))
    }

    /// A 404 with a sentence when the order or the task is not there.
    pub(crate) fn need_task(&self, id: &str, task: &str) -> Reply<()> {
        self.need_order(id)?;
        if self.factory.engine.task_defs(id)?.contains_key(task) {
            return Ok(());
        }
        Err(Refusal::new(404, format!("There is no task named {task} in order {id}.")))
    }
}

/// Answers requests until the person stops the factory: Ctrl+C, a stop signal, or the terminal closes. The loops and the agents
/// have stopped when it returns. A second Ctrl+C ends it at once.
pub fn serve(app: &Arc<App>, listener: std::net::TcpListener) -> factory_core::Result<()> {
    let stays = outlives_terminal();
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).max_blocking_threads(16).enable_all().build()?;
    let served: std::io::Result<()> = runtime.block_on(async {
        listener.set_nonblocking(true)?;
        let listener = tokio::net::TcpListener::from_std(listener)?;
        let (stop, stopped) = tokio::sync::watch::channel(false);
        let asked = |mut stopped: tokio::sync::watch::Receiver<bool>| async move {
            let _ = stopped.wait_for(|stop| *stop).await;
        };
        let answer = axum::serve(listener, app.router()).with_graceful_shutdown(asked(stopped.clone()));
        let guard = app.factory.guard.clone();
        tokio::spawn(async move {
            stop_signal(stays).await;
            // a closed terminal takes no text: `println!` would panic, and the factory would not stop
            let _ = writeln!(std::io::stdout(), "Stopping: the agents at work are stopped, and everything that is finished is kept.");
            let _ = stop.send(true);
            stop_signal(stays).await;
            guard.stop_all();
            std::process::exit(130);
        });
        tokio::select! {
            done = answer => done,
            () = async { asked(stopped).await; tokio::time::sleep(FINISH_WITHIN).await } => Ok(()),
        }
    });
    app.stop();
    runtime.shutdown_timeout(Duration::from_secs(1));
    Ok(served?)
}

/// Comes back when the factory is asked to stop. A closed terminal asks for it too, unless the factory `stays`.
async fn stop_signal(stays: bool) {
    let closed = if stays { SignalKind::terminate() } else { SignalKind::hangup() };
    let kinds = [SignalKind::interrupt(), SignalKind::terminate(), closed];
    let [Ok(mut a), Ok(mut b), Ok(mut c)] = kinds.map(signal) else {
        return std::future::pending().await;        // no signals here: the default ends the program
    };
    tokio::select! { _ = a.recv() => {}, _ = b.recv() => {}, _ = c.recv() => {} }
}

// ───────────────────────── answers ─────────────────────────

/// What a request handler gives back.
pub(crate) type Reply<T> = Result<T, Refusal>;

/// An answer that says no: a status and one plain sentence.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Refusal {
    pub status: StatusCode,
    pub detail: String,
}
impl Refusal {
    pub fn new(status: u16, detail: impl Into<String>) -> Refusal {
        Refusal { status: StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR), detail: detail.into() }
    }
}
impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        (self.status, Json(json!({"detail": self.detail}))).into_response()
    }
}
/// A rule that says no is a conflict (409). Anything else is the factory's own trouble (500). Where Python answered another status,
/// the handler says so itself: `.map_err(|e| Refusal::new(400, e.to_string()))`.
impl From<Error> for Refusal {
    fn from(e: Error) -> Refusal {
        match e {
            Error::Invalid(text) => Refusal::new(409, text),
            other => Refusal::new(500, format!("The factory could not do that: {other}")),
        }
    }
}
impl From<std::io::Error> for Refusal {
    fn from(e: std::io::Error) -> Refusal {
        Error::from(e).into()
    }
}

/// Runs a handler's work on a thread that may wait (the database, files, programs).
pub(crate) async fn work<T, F>(app: Arc<App>, job: F) -> Reply<T>
where
    T: Send + 'static,
    F: FnOnce(&App) -> Reply<T> + Send + 'static,
{
    match tokio::task::spawn_blocking(move || job(&app)).await {
        Ok(done) => done,
        Err(_) => Err(Refusal::new(500, "The factory hit an error while it worked on this.")),
    }
}

/// `work` for an answer that is JSON.
pub(crate) async fn answer<F>(app: Arc<App>, job: F) -> Reply<Json<Value>>
where
    F: FnOnce(&App) -> Reply<Value> + Send + 'static,
{
    work(app, job).await.map(Json)
}

/// The media type of a Content-Type header, in lower case, without its parameters.
fn media_type(value: &axum::http::HeaderValue) -> String {
    value.to_str().unwrap_or("").split(';').next().unwrap_or("").trim().to_ascii_lowercase()
}

/// The JSON object a request holds. An empty request counts as `{}` for `Body<true>`, and is refused for `Body<false>`.
pub(crate) struct Body<const MAY_BE_EMPTY: bool>(pub Map<String, Value>);

/// A JSON object whose numbers are plain: NaN, Infinity and a number too big for a float are refused. (`py::loads` reads them
/// as null, which would be stored.)
pub(crate) struct PlainBody(pub Map<String, Value>);

impl<S: Send + Sync, const MAY_BE_EMPTY: bool> FromRequest<S> for Body<MAY_BE_EMPTY> {
    type Rejection = Refusal;
    async fn from_request(request: Request, state: &S) -> Result<Self, Refusal> {
        read_object(request, state, MAY_BE_EMPTY, false).await.map(Body)
    }
}

impl<S: Send + Sync> FromRequest<S> for PlainBody {
    type Rejection = Refusal;
    async fn from_request(request: Request, state: &S) -> Result<Self, Refusal> {
        read_object(request, state, false, true).await.map(PlainBody)
    }
}

async fn read_object<S: Send + Sync>(
    request: Request,
    state: &S,
    may_be_empty: bool,
    plain: bool,
) -> Result<Map<String, Value>, Refusal> {
    let not_json = request.headers().get(CONTENT_TYPE).is_some_and(|v| media_type(v) != "application/json");
    let bytes = Bytes::from_request(request, state).await.map_err(|e| match e.status() {
        StatusCode::PAYLOAD_TOO_LARGE => Refusal::new(413, "The request is larger than 32 MB."),
        status => Refusal::new(status.as_u16(), e.body_text()),
    })?;
    let has_body = !bytes.iter().all(u8::is_ascii_whitespace);
    if has_body && not_json {
        // a second fence against other websites: a form posted from elsewhere is never JSON
        return Err(Refusal::new(415, "Send JSON (Content-Type: application/json)."));
    }
    let text = String::from_utf8_lossy(&bytes);
    match py::loads(&text) {
        Ok(Value::Object(_)) if plain && holds_non_number(&text) => {
            Err(Refusal::new(400, "A number in the request is NaN or Infinity, which is not allowed."))
        }
        Ok(Value::Object(map)) => Ok(map),
        Ok(Value::Null) if may_be_empty => Ok(Map::new()),
        Err(_) if may_be_empty && bytes.iter().all(u8::is_ascii_whitespace) => Ok(Map::new()),
        _ => Err(Refusal::new(422, "The request must hold one JSON object.")),
    }
}

/// True when a JSON text holds NaN, Infinity or -Infinity outside a string, or a number too big for a float.
fn holds_non_number(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut in_text = false;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if in_text {
            match b {
                b'\\' => i += 1,
                b'"' => in_text = false,
                _ => {}
            }
        } else if b == b'"' {
            in_text = true;
        } else if ["NaN", "Infinity", "-Infinity"].iter().any(|word| bytes[i..].starts_with(word.as_bytes())) {
            return true;
        } else if b == b'-' || b.is_ascii_digit() {
            let rest = &bytes[i..];
            let len = rest
                .iter()
                .position(|c| !matches!(c, b'0'..=b'9' | b'+' | b'-' | b'.' | b'e' | b'E'))
                .unwrap_or(rest.len());
            if text.get(i..i + len).and_then(|number| number.parse::<f64>().ok()).is_some_and(f64::is_infinite) {
                return true;
            }
            i += len;
            continue;
        }
        i += 1;
    }
    false
}
