//! Tests of the static pages and of the files of an order (tests/test_server.py).

use super::super::testkit::site;
use super::file_answer;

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
    assert_eq!(type_of(&write("chip.gds"), None), "text/plain; charset=utf-8");
    assert_eq!(type_of(&write("run.log"), None), "text/plain; charset=utf-8");
    assert_eq!(type_of(&write("README"), None), "text/plain; charset=utf-8");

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
