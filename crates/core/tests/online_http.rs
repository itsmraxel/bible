//! End-to-end test of the YouVersion online provider against a local mock HTTP server.
//! Response bodies use YouVersion's HTML/JSON format filled with public-domain (KJV) text.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bible_core::books::{BookId, ChapterIdx, VerseRef};
use bible_core::library::{Chapter, Library};
use bible_core::online::youversion::{self, YouVersion};
use bible_core::online::{OnlineConfig, ProviderKind};

fn isolate_keychain() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    // SAFETY: every test calls this first, and `call_once` blocks the others until it is set.
    ONCE.call_once(|| unsafe { std::env::set_var("BIBLE_RS_KEYCHAIN_SERVICE", "bible-rs-tests") });
}

#[derive(Debug, Clone)]
struct Req {
    path: String,
    headers: Vec<(String, String)>,
}

type Handler = dyn Fn(&str) -> (u16, String) + Send + Sync;

fn serve(handler: Arc<Handler>) -> (String, Arc<Mutex<Vec<Req>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let log = Arc::new(Mutex::new(Vec::new()));
    let log2 = log.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            if reader.read_line(&mut line).is_err() {
                continue;
            }
            let path = line.split_whitespace().nth(1).unwrap_or("").to_string();
            let mut headers = Vec::new();
            loop {
                let mut h = String::new();
                if reader.read_line(&mut h).is_err() || h.trim().is_empty() {
                    break;
                }
                if let Some((k, v)) = h.trim().split_once(':') {
                    headers.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
                }
            }
            let (status, body) = handler(&path);
            log2.lock().unwrap().push(Req { path, headers });
            let _ = write!(
                stream,
                "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    (base, log)
}

fn temp_dir(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("hephzibah-online-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

fn notifier() -> (Arc<dyn Fn() + Send + Sync>, Receiver<()>) {
    let (tx, rx) = channel();
    let tx = Mutex::new(tx);
    (
        Arc::new(move || {
            let _ = tx.lock().unwrap().send(());
        }),
        rx,
    )
}

fn wait_ready(lib: &Library, id: &str, c: ChapterIdx, rx: &Receiver<()>) -> Chapter {
    for _ in 0..50 {
        match lib.chapter(id, c) {
            Chapter::Pending => {
                let _ = rx.recv_timeout(Duration::from_millis(200));
            }
            other => return other,
        }
    }
    panic!("timed out")
}

const YVP_PASSAGE_BODY: &str = r#"{"id":"JHN.3","reference":"John 3","content":"<div class=\"s1 yv-h\">Jesus Teaches Nicodemus</div><div class=\"p\"><span class=\"yv-v\" v=\"16\"><span class=\"yv-vlbl\">16&nbsp;</span><span class=\"wj\">For God so loved the world, that he gave his only begotten Son,</span></span><span class=\"yv-v\" v=\"17\"><span class=\"yv-vlbl\">17&nbsp;</span>For God sent not his Son into the world to condemn the world.</span></div>"}"#;

const YVP_META_BODY: &str = r#"{"id":1,"abbreviation":"KJV","title":"King James Version","language_tag":"en","copyright":"Public Domain.","promotional_content":"Read more at bible.com."}"#;

#[test]
fn youversion_lists_bibles_fetches_chapters_and_handles_errors() {
    isolate_keychain();
    let (base, log) = serve(Arc::new(|path: &str| {
        if path.starts_with("/v1/bibles?page_size=99&language_ranges[]=zz") {
            (204, String::new())
        } else if path.contains("page_token=p2") {
            (
                200,
                r#"{"data":[{"id":3034,"abbreviation":"BSB","title":"Berean Standard Bible","language_tag":"en","copyright":"Public Domain."}]}"#
                    .into(),
            )
        } else if path.starts_with("/v1/bibles?page_size=99") {
            (
                200,
                r#"{"data":[{"id":1,"abbreviation":"KJV","title":"King James Version","language_tag":"en","copyright":"Public Domain."}],"next_page_token":"p2"}"#
                    .into(),
            )
        } else if path == "/v1/bibles/1" {
            (200, YVP_META_BODY.to_string())
        } else if path.starts_with("/v1/bibles/1/passages/JHN.3") {
            (200, YVP_PASSAGE_BODY.to_string())
        } else if path.starts_with("/v1/bibles/999/passages/") {
            (429, "Rate limit exceeded".into())
        } else {
            (404, "{}".into())
        }
    }));

    // Pagination & 204 No Content handling.
    let bibles = youversion::list_bibles(&format!("{base}/v1"), "YVP_KEY", &["en"]).unwrap();
    assert_eq!(bibles.len(), 2);
    assert_eq!(bibles[0].abbreviation, "BSB");
    assert_eq!(bibles[1].abbreviation, "KJV");
    let empty = youversion::list_bibles(&format!("{base}/v1"), "YVP_KEY", &["zz"]).unwrap();
    assert!(empty.is_empty());

    // Fetch a chapter, verify X-YVP-App-Key header, HTML parsing, attribution, and disk cache.
    let dir = temp_dir("youversion");
    let (notify, rx) = notifier();
    let mut lib = Library::open(&dir, notify);
    let cfg = OnlineConfig {
        id: "yv-1".into(),
        abbrev: "KJV".into(),
        name: "King James Version".into(),
        provider: ProviderKind::YouVersion { bible_id: 1 },
        copyright: String::new(),
    };
    lib.add_online_with_source(cfg.clone(), Arc::new(YouVersion::with_base(&format!("{base}/v1"), 1)));
    let jn3 = ChapterIdx::new(BookId(42), 3).unwrap();
    assert!(matches!(lib.chapter("yv-1", jn3), Chapter::NoKey));

    lib.set_api_key("youversion-api-key", "YVP_SECRET").unwrap();
    let Chapter::Ready(t) = wait_ready(&lib, "yv-1", jn3, &rx) else { panic!("not ready") };
    let v16 = t.find(VerseRef::new(BookId(42), 3, 16)).unwrap();
    assert_eq!(v16.text, "For God so loved the world, that he gave his only begotten Son,");
    assert!(lib.get("yv-1").unwrap().copyright().contains("Public Domain."));
    assert!(lib.get("yv-1").unwrap().copyright().contains("bible.com"));

    let passage_req =
        log.lock().unwrap().iter().find(|r| r.path.contains("/passages/JHN.3")).cloned().unwrap();
    assert!(passage_req.headers.contains(&("x-yvp-app-key".into(), "YVP_SECRET".into())));
    assert!(passage_req.path.contains("format=html"));

    // Switching versions releases RAM. Reopening uses disk without another HTTP request.
    let requests = log.lock().unwrap().len();
    let weak = Arc::downgrade(&t);
    drop(t);
    lib.retain_columns(&["kjv".into()]);
    assert!(weak.upgrade().is_none());
    let Chapter::Ready(restored) = wait_ready(&lib, "yv-1", jn3, &rx) else { panic!("not restored") };
    assert_eq!(restored.verse_count(), 2);
    assert_eq!(log.lock().unwrap().len(), requests);

    // Plain-text 429 rate limit surfaces cleanly without a JSON parse panic.
    let limited_cfg = OnlineConfig {
        id: "yv-999".into(),
        abbrev: "LIM".into(),
        name: "Rate Limited".into(),
        provider: ProviderKind::YouVersion { bible_id: 999 },
        copyright: String::new(),
    };
    lib.add_online_with_source(limited_cfg, Arc::new(YouVersion::with_base(&format!("{base}/v1"), 999)));
    match wait_ready(&lib, "yv-999", jn3, &rx) {
        Chapter::Failed(m) => assert!(m.contains("rate limit") && m.contains("429"), "{m}"),
        _ => panic!("expected 429 failure"),
    }

    lib.set_api_key("youversion-api-key", "").unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}
