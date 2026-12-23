//! Tests of the static pages and of the files of an order (tests/test_server.py).

use super::super::testkit::site;
use super::{Pieces, file_answer};
use futures_core::Stream;
use std::future::poll_fn;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::pin::Pin;
use std::time::{Duration, Instant};

/// What Python 3.12's `mimetypes.guess_type` answers for each name, recorded on the machine that runs these tests. A name it
/// does not know is `application/octet-stream` here (a binary GDS is saved, not shown). The charset is added to the text
/// types, as Starlette does.
const RECORDED: &[(&str, &str)] = &[
    ("a.txt", "text/plain"), ("a.log", "text/plain"), ("a.md", "text/markdown"), ("a.csv", "text/csv"),
    ("a.tsv", "text/tab-separated-values"), ("a.json", "application/json"), ("a.yaml", "application/yaml"),
    ("a.py", "text/x-python"), ("a.c", "text/x-csrc"), ("a.h", "text/x-chdr"), ("a.v", "text/plain"),
    ("a.sp", "text/plain"), ("a.cir", "text/plain"), ("a.spice", "text/plain"), ("a.lib", "text/plain"),
    ("a.svg", "image/svg+xml"), ("a.png", "image/png"), ("a.jpg", "image/jpeg"), ("a.jpeg", "image/jpeg"),
    ("a.gif", "image/gif"), ("a.webp", "image/webp"), ("a.pdf", "application/pdf"), ("a.gds", "application/octet-stream"),
    ("a.oas", "application/vnd.fujitsu.oasys"), ("a.lef", "text/plain"), ("a.def", "text/plain"),
    ("a.gz", "application/octet-stream"),
    ("a.zip", "application/zip"), ("a.tar", "application/x-tar"), ("a.npz", "application/octet-stream"),
    ("a.npy", "application/octet-stream"), ("a.pt", "application/vnd.snesdev-page-table"), ("a.bin", "application/octet-stream"),
    ("a.html", "text/html"), ("a.htm", "text/html"), ("a.xhtml", "application/xhtml+xml"), ("a.xml", "application/xml"),
    ("a.js", "text/javascript"), ("a.mjs", "text/javascript"), ("a.css", "text/css"), ("a.wasm", "application/wasm"),
    ("a.mp4", "video/mp4"), ("a.woff2", "font/woff2"), ("a.ico", "image/vnd.microsoft.icon"),
    ("README", "application/octet-stream"), ("a.tar.gz", "application/x-tar"), ("a.html.gz", "text/html"),
    ("A.HTML", "text/html"),
    ("A.GDS", "application/octet-stream"), ("a.sh", "text/x-sh"), ("a.tex", "text/x-tex"),
    ("a.rst", "text/prs.fallenstein.rst"), ("a.jsonld", "application/ld+json"),
];

#[test]
fn test_content_types_are_the_ones_python_gives() {
    let dir = tempfile::tempdir().unwrap();
    for (name, python) in RECORDED {
        let path = dir.path().join(name);
        std::fs::write(&path, "x").unwrap();
        let want = if python.starts_with("text/") { format!("{python}; charset=utf-8") } else { python.to_string() };
        let got = file_answer(&path, None).unwrap();
        assert_eq!(got.headers()["content-type"], want.as_str(), "{name}");
    }
}

#[test]
fn test_what_a_browser_would_run_is_a_download_and_nothing_else_is() {
    let s = site();
    let oid = s.order();
    let folder = s.runs.join(&oid).join("pages").join("trace-ops").join("abc");
    std::fs::create_dir_all(&folder).unwrap();
    for name in ["page.html", "page.htm", "page.xhtml", "page.xml", "page.svg", "page.js"] {
        std::fs::write(folder.join(name), "x").unwrap();
        let r = s.get(&format!("/api/orders/{oid}/files/trace-ops/abc/{name}"));
        assert_eq!(r.header("content-disposition"), format!("attachment; filename=\"{name}\""), "{name}");
    }
    for name in ["page.txt", "page.json", "page.png", "page.css", "page.md", "page.pdf", "page.mjs"] {
        std::fs::write(folder.join(name), "x").unwrap();
        let r = s.get(&format!("/api/orders/{oid}/files/trace-ops/abc/{name}"));
        assert_eq!(r.header("content-disposition"), "", "{name}");
    }
}

#[test]
fn test_a_folder_address_without_the_slash_is_redirected_to_it() {
    let s = site();
    for folder in ["/blueprint", "/web", "/blueprint-src"] {
        let r = s.get(folder);
        assert_eq!(r.status, 307, "{folder}");
        assert_eq!(r.header("location"), format!("http://testserver{folder}/"), "{folder}");
    }
    assert_eq!(s.get("/blueprint/").status, 200);
}

#[test]
fn test_a_wrong_method_on_a_known_address_is_405_with_a_sentence() {
    let s = site();
    let r = s.post("/api/health", serde_json::json!({}));
    assert_eq!(r.status, 405);
    assert_eq!(r.json(), serde_json::json!({"detail": "Method Not Allowed"}));
}

/// The pieces of a file that gets shorter while it is sent end with an error, not with a hang.
#[test]
fn test_a_file_that_gets_shorter_while_it_is_sent_ends_with_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("short.bin");
    std::fs::write(&path, vec![7u8; 1 << 20]).unwrap();
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let mut pieces = Pieces::new(std::fs::File::open(&path).unwrap(), 2 << 20);
    let mut got = 0usize;
    let error = rt.block_on(async {
        loop {
            match poll_fn(|cx| Pin::new(&mut pieces).poll_next(cx)).await {
                Some(Ok(bytes)) => got += bytes.len(),
                Some(Err(e)) => break Some(e),
                None => break None,
            }
        }
    });
    assert_eq!(got, 1 << 20);
    assert_eq!(error.map(|e| e.kind()), Some(std::io::ErrorKind::UnexpectedEof));
}

/// Forty browsers ask for a 20 MB file and read nothing. The server still answers, and every browser that reads gets the file.
#[test]
fn test_slow_browsers_do_not_stop_the_server() {
    let s = site();
    let oid = s.order();
    let folder = s.runs.join(&oid).join("pages").join("trace-ops").join("big");
    std::fs::create_dir_all(&folder).unwrap();
    let content: Vec<u8> = (0..20usize << 20).map(|i| (i % 251) as u8).collect();
    std::fs::write(folder.join("big.bin"), &content).unwrap();

    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let listener = rt.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
    let addr = listener.local_addr().unwrap();
    let app = s.app.clone();
    rt.spawn(async move { axum::serve(listener, app.router()).await.unwrap() });

    let ask = |path: &str| format!("GET {path} HTTP/1.1\r\nHost: testserver\r\nConnection: close\r\n\r\n");
    let file = format!("/api/orders/{oid}/files/trace-ops/big/big.bin");
    let slow: Vec<TcpStream> = (0..40)
        .map(|_| {
            let mut c = TcpStream::connect(addr).unwrap();
            c.write_all(ask(&file).as_bytes()).unwrap();
            c
        })
        .collect();
    std::thread::sleep(Duration::from_millis(300));

    let started = Instant::now();
    let mut probe = TcpStream::connect(addr).unwrap();
    probe.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    probe.write_all(ask("/api/settings").as_bytes()).unwrap();
    let mut answer = String::new();
    probe.read_to_string(&mut answer).unwrap();
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer:.80}");
    assert!(started.elapsed() < Duration::from_secs(1), "{:?}", started.elapsed());

    for mut client in slow {
        client.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
        let mut all = Vec::new();
        client.read_to_end(&mut all).unwrap();
        let split = all.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
        let head = String::from_utf8_lossy(&all[..split]).to_string();
        assert!(head.starts_with("HTTP/1.1 200") && head.contains("content-length: 20971520"), "{head}");
        assert!(all[split..] == content[..], "the body is not the file");
    }
    drop(rt);
}

#[test]
fn test_files_route_serves_only_the_pages_folder() {
    let s = site();
    let oid = s.order();
    let pages = s.runs.join(&oid).join("pages").join("trace-ops").join("abc");
    std::fs::create_dir_all(&pages).unwrap();
    std::fs::write(pages.join("result.txt"), "a result").unwrap();
    std::fs::create_dir_all(s.runs.join(&oid).join("tests")).unwrap();
    std::fs::write(s.runs.join(&oid).join("tests").join("hidden.py"), "secret test").unwrap();
    std::fs::write(s.runs.join("secret.txt"), "outside").unwrap();

    let ok = s.get(&format!("/api/orders/{oid}/files/trace-ops/abc/result.txt"));
    assert!(ok.status == 200 && ok.text() == "a result");
    assert_eq!(s.get(&format!("/api/orders/{oid}/files/..%2F..%2Fsecret.txt")).status, 403);
    assert_eq!(s.get(&format!("/api/orders/{oid}/files/..%2Ftests%2Fhidden.py")).status, 403);
    assert_eq!(s.get(&format!("/api/orders/{oid}/files/missing.txt")).status, 404);
}

#[test]
fn test_static_pages() {
    let s = site();
    assert_eq!(s.get("/").status, 200);
    assert!(s.get("/").text().to_lowercase().contains("<html"));
    assert_eq!(s.get("/live/graph.html").status, 200);
    assert_eq!(s.get("/blueprint/").status, 200);
    assert_eq!(s.get("/web/app.js").status, 200);
    assert_eq!(s.get("/blueprint-src/data.json").status, 200);
    assert_eq!(s.get("/web/").status, 404);
    assert_eq!(s.get("/web/../Cargo.toml").status, 404);
    assert_eq!(s.get("/blueprint-src/../../Cargo.toml").status, 404);
    assert_eq!(s.get("/web/app.js").header("cache-control"), "no-cache");
}

#[test]
fn test_posted_pages_and_images_are_data_that_a_browser_never_runs() {
    let s = site();
    let oid = s.order();
    let folder = s.runs.join(&oid).join("pages").join("trace-ops").join("abc");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("page.html"), "<script>document.querySelector('button').click()</script>").unwrap();
    std::fs::write(folder.join("x.svg"), "<svg xmlns='http://www.w3.org/2000/svg' onload='alert(1)'/>").unwrap();
    std::fs::write(folder.join("result.txt"), "a result").unwrap();
    let policy = "sandbox; default-src 'none'; style-src 'unsafe-inline'; img-src 'self' data:";

    for name in ["page.html", "x.svg"] {
        let r = s.get(&format!("/api/orders/{oid}/files/trace-ops/abc/{name}"));
        assert_eq!(r.status, 200);
        assert_eq!(r.header("x-content-type-options"), "nosniff");
        assert_eq!(r.header("content-security-policy"), policy);
        assert!(r.header("content-disposition").starts_with("attachment"));
    }
    let plain = s.get(&format!("/api/orders/{oid}/files/trace-ops/abc/result.txt"));
    assert_eq!(plain.header("x-content-type-options"), "nosniff");
    assert_eq!(plain.header("content-security-policy"), policy);
    assert_eq!(plain.header("content-disposition"), "");
    let missing = s.get(&format!("/api/orders/{oid}/files/trace-ops/abc/none.html"));
    assert_eq!(missing.status, 404);
    assert_eq!(missing.header("content-security-policy"), policy);
    let gone = s.get("/api/orders/order-99/files/x.html");
    assert!(gone.status == 404 && gone.header("x-content-type-options") == "nosniff");
}

#[test]
fn test_file_answers_carry_the_content_type_and_the_download_name() {
    let dir = tempfile::tempdir().unwrap();
    let write = |name: &str| {
        let path = dir.path().join(name);
        std::fs::write(&path, "x").unwrap();
        path
    };
    let type_of = |path: &std::path::Path, save_as: Option<&str>| {
        let response = file_answer(path, save_as).unwrap_or_else(|_| panic!("no answer for {}", path.display()));
        response.headers()["content-type"].to_str().unwrap().to_string()
    };
    assert_eq!(type_of(&write("a.html"), None), "text/html; charset=utf-8");
    assert_eq!(type_of(&write("a.js"), None), "text/javascript; charset=utf-8");
    assert_eq!(type_of(&write("a.json"), None), "application/json");
    assert_eq!(type_of(&write("a.svg"), None), "image/svg+xml");
    assert_eq!(type_of(&write("a.zip"), None), "application/zip");
    assert_eq!(type_of(&write("chip.gds"), None), "application/octet-stream");
    assert_eq!(type_of(&write("run.log"), None), "text/plain; charset=utf-8");
    assert_eq!(type_of(&write("README"), None), "application/octet-stream");

    let plain = file_answer(&write("report.txt"), Some("report.txt")).unwrap();
    assert_eq!(plain.headers()["content-disposition"], "attachment; filename=\"report.txt\"");
    let odd = file_answer(&write("a.html"), Some("café report.html")).unwrap();
    assert_eq!(odd.headers()["content-disposition"], "attachment; filename*=utf-8''caf%C3%A9%20report.html");
}

#[test]
fn test_a_large_file_is_sent_in_pieces_and_whole() {
    let s = site();
    let oid = s.order();
    let folder = s.runs.join(&oid).join("pages/trace-ops/abc");
    std::fs::create_dir_all(&folder).unwrap();
    let bytes: Vec<u8> = (0..(8usize << 20) + 12_345).map(|i| b'a' + (i % 23) as u8).collect();
    std::fs::write(folder.join("chip.gds"), &bytes).unwrap();
    let r = s.get(&format!("/api/orders/{oid}/files/trace-ops/abc/chip.gds"));
    assert_eq!(r.status, 200);
    assert_eq!(r.header("content-length"), bytes.len().to_string());
    assert!(r.body == bytes, "{} of {} bytes came", r.body.len(), bytes.len());
}
