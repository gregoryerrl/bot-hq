//! Webview-driven web search — a model-agnostic `web_search` MCP tool.
//!
//! Runs INSIDE bot-hq's process, so it works for any agent model (a reviewer
//! on a third-party gateway included): a hidden Tauri webview navigates a search
//! engine, and Rust polls the rendered DOM via `Webview::eval_with_callback`
//! (a RUST-initiated eval whose JSON result returns through a callback).
//!
//! Why eval, not `invoke`: Tauri v2 structurally blocks a remote-origin page
//! from invoking app `#[tauri::command]`s (the ACL permission schema only
//! knows `core:*`/plugin permissions). `eval_with_callback` inverts the
//! direction (Rust → webview → callback → Rust), bypassing the IPC ACL — no
//! capability, no command, no initialization script. Reading the
//! server-rendered DOM directly also dodges hidden-webview timer throttling.
//!
//! Engine FALLBACK CASCADE: engines (Google → Startpage → Bing) are tried in
//! order; the first to return non-empty, titled results wins. A CAPTCHA / empty
//! page (e.g. Google's intermittent consent interstitial) / timeout falls
//! through to the next engine, so a single engine misbehaving mid-task doesn't
//! break search. The caller may pass `engine` to try a preferred one first
//! (still falling back to the rest). Bing is the proven anchor.
//!
//! Serialized one-at-a-time (a process-global permit). Each engine attempt
//! has its OWN hidden window (`search-<n>`) and ALWAYS destroys it — also when
//! the search is dropped mid-way (a caller's timeout): a guard closes it on
//! drop. A window still closing can therefore never be built over, nor its
//! page read by the next search (EYES-2, slice 1b H; until then one fixed
//! `search` label was reused, and a search dropped mid-attempt left its page
//! for the next one to read). The window is reached through
//! [`SearchSurface`], which the tests fake.
//!
//! **No log line carries the query** (EYES-2): an engine URL embeds it, so
//! only the engine's name is logged. The meeting's searches are meeting
//! content, and its logs are metadata only.

use serde::{Deserialize, Serialize};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{oneshot, Semaphore};

/// The hidden search windows' labels: this prefix and a number never reused.
const SEARCH_WEBVIEW_PREFIX: &str = "search-";

/// The next search window's number.
static NEXT_WINDOW: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Per-engine wall-clock budget (page load + render + scrape) before falling
/// through to the next engine.
const PER_ENGINE_DEADLINE: Duration = Duration::from_secs(8);

/// Delay between DOM-scrape attempts while a page is still rendering.
const POLL_INTERVAL: Duration = Duration::from_millis(700);

/// Per-eval callback wait (a single `eval_with_callback` round-trip).
const EVAL_TIMEOUT: Duration = Duration::from_secs(3);


/// Serializes searches to one at a time (the webview label is fixed).
static SEARCH_PERMIT: LazyLock<Semaphore> = LazyLock::new(|| Semaphore::new(1));

/// Shared CAPTCHA / bot-wall detector JS (returns `{error:'captcha'}`).
const CAPTCHA_JS: &str = "var __t=(document.body&&document.body.innerText||'').toLowerCase(); \
if(__t.indexOf('captcha')!==-1||__t.indexOf('are you a robot')!==-1||__t.indexOf('unusual traffic')!==-1\
||__t.indexOf('confirm this search was made by a human')!==-1||__t.indexOf('detected unusual')!==-1) \
return {error:'captcha'};";

/// One search result row, returned to the agent.
#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, PartialEq)]
pub struct Hit {
    pub title: String,
    pub url: String,
    pub snippet: String,
}

/// Shape the extraction JS evaluates to (Tauri serializes the eval result to a
/// JSON string; we parse it back into this).
#[derive(Debug, Deserialize)]
struct ExtractResult {
    #[serde(default)]
    results: Option<Vec<Hit>>,
    #[serde(default)]
    error: Option<String>,
}

/// A search engine in the fallback cascade: a results-URL builder + the JS that
/// scrapes its results page into `{results:[...]}` or `{error:'captcha'}`.
struct Engine {
    name: &'static str,
    url: fn(&str) -> String,
    extract: fn() -> String,
}

/// Default priority. Google first (best results when not bot-detected),
/// Startpage (Google's index, fewer interstitials), Bing as the proven anchor.
/// The caller can put any of these first via the `engine` arg.
const ENGINES: &[Engine] = &[
    Engine {
        name: "google",
        url: google_url,
        extract: google_extract,
    },
    Engine {
        name: "startpage",
        url: startpage_url,
        extract: startpage_extract,
    },
    Engine {
        name: "bing",
        url: bing_url,
        extract: bing_extract,
    },
];

/// The engine names (kept in sync with [`ENGINES`]). Test-only since round 7
/// (2026-08-17): no production caller — the handler validates `engine` against
/// [`ENGINES`] directly — kept as a test seam, not shipped.
#[cfg(test)]
pub const ENGINE_NAMES: &[&str] = &["google", "startpage", "bing"];

/// Percent-encode a query per RFC 3986 unreserved set (ALPHA / DIGIT / -._~);
/// everything else becomes %XX. Avoids pulling in a urlencoding crate.
fn encode_query(q: &str) -> String {
    let mut out = String::with_capacity(q.len() * 3);
    for b in q.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn google_url(q: &str) -> String {
    format!("https://www.google.com/search?q={}&hl=en", encode_query(q))
}

fn startpage_url(q: &str) -> String {
    format!("https://www.startpage.com/sp/search?query={}", encode_query(q))
}

fn bing_url(q: &str) -> String {
    format!("https://www.bing.com/search?q={}", encode_query(q))
}

/// Google extraction (best-guess selectors — Google's DOM is obfuscated and
/// shifts; tune from live results). Walks result `h3`s up to their anchor,
/// decodes `/url?q=` redirects, requires a non-empty title (rejects the
/// empty-titled junk of Google's consent interstitial → falls through), and
/// falls back to container text when the snippet selectors miss.
fn google_extract() -> String {
    format!(
        r#"(function() {{
  {CAPTCHA_JS}
  function gUrl(href) {{
    try {{
      if (href.indexOf('/url?') !== -1) {{
        var m = href.match(/[?&](?:q|url)=([^&]+)/);
        if (m) return decodeURIComponent(m[1]);
      }}
    }} catch (e) {{}}
    return href;
  }}
  var hits = [], seen = {{}};
  var h3s = document.querySelectorAll('#search h3, #rso h3, div.g h3');
  for (var i = 0; i < h3s.length; i++) {{
    var h3 = h3s[i];
    var a = h3.closest ? h3.closest('a') : null;
    if (!a) {{ var p = h3.parentElement; while (p && p.tagName !== 'A') p = p.parentElement; a = p; }}
    if (a && a.href) {{
      var u = gUrl(a.href);
      var title = (h3.innerText || '').trim();
      if (!title || u.indexOf('http') !== 0 || seen[u]) continue;
      seen[u] = 1;
      var cont = h3.closest ? h3.closest('div.g, div[data-hveid], div[data-sokoban-container]') : null;
      var sn = cont ? cont.querySelector('div[data-sncf] span, .VwiC3b, span.aCOpRe, .lyLwlc, .yDYNvb') : null;
      var snippet = sn ? (sn.innerText || '').trim() : '';
      if (!snippet && cont) {{
        var ct = (cont.innerText || '').replace(/\s+/g, ' ').trim();
        var idx = ct.indexOf(title);
        if (idx >= 0) ct = ct.slice(idx + title.length).trim();
        snippet = ct.slice(0, 300);
      }}
      hits.push({{ title: title, url: u, snippet: snippet }});
    }}
  }}
  return {{ results: hits }};
}})()"#
    )
}

/// Startpage extraction — Startpage proxies Google's index without Google's
/// BotGuard, with cleaner server-rendered HTML. Selectors are best-guess
/// (live-tunable); requires a non-empty title.
fn startpage_extract() -> String {
    format!(
        r#"(function() {{
  {CAPTCHA_JS}
  var hits = [];
  var nodes = document.querySelectorAll('.result, .w-gl__result');
  for (var i = 0; i < nodes.length; i++) {{
    var li = nodes[i];
    // Title link carries the real URL; `.wgl-title` is the page title (NOT
    // `.wgl-site-title`, the source label). `.description` is the snippet.
    var a = li.querySelector('a.result-title, a.result-link');
    var titleEl = li.querySelector('.wgl-title') || a;
    var sn = li.querySelector('.description, .w-gl__description');
    var title = titleEl ? (titleEl.innerText || '').trim() : '';
    var href = a ? (a.href || '') : '';
    if (href && title && href.indexOf('http') === 0) {{
      hits.push({{ title: title, url: href, snippet: sn ? (sn.innerText || '').trim() : '' }});
    }}
  }}
  return {{ results: hits }};
}})()"#
    )
}

/// Bing extraction (proven). Decodes Bing's `bing.com/ck/a?...&u=a1<base64url>`
/// click-redirects into real destination URLs; requires a non-empty title.
fn bing_extract() -> String {
    format!(
        r#"(function() {{
  {CAPTCHA_JS}
  function realUrl(href) {{
    try {{
      var m = href.match(/[?&]u=([^&]+)/);
      if (href.indexOf('bing.com/ck/a') !== -1 && m) {{
        var enc = decodeURIComponent(m[1]);
        if (enc.slice(0, 2) === 'a1') enc = enc.slice(2);
        var b64 = enc.replace(/-/g, '+').replace(/_/g, '/');
        while (b64.length % 4) b64 += '=';
        return atob(b64);
      }}
    }} catch (e) {{}}
    return href;
  }}
  var hits = [];
  var nodes = document.querySelectorAll('li.b_algo');
  for (var i = 0; i < nodes.length; i++) {{
    var li = nodes[i];
    var a = li.querySelector('h2 a');
    var sn = li.querySelector('.b_caption p') || li.querySelector('.b_algoSlug') || li.querySelector('p');
    var title = a ? (a.innerText || '').trim() : '';
    if (a && a.href && title) {{
      hits.push({{ title: title, url: realUrl(a.href), snippet: sn ? (sn.innerText || '').trim() : '' }});
    }}
  }}
  return {{ results: hits }};
}})()"#
    )
}

/// The hidden windows a search drives: the app's Tauri windows, or a fake in
/// the tests. Every call names the window by its own label.
pub(crate) trait SearchSurface: Send + Sync {
    /// Schedule building the hidden window `label` at `url`.
    fn open(&self, label: &str, url: tauri::Url) -> Result<(), String>;
    /// One DOM read of window `label`: the script's JSON result, or `None`
    /// (no window, an error, or no answer within [`EVAL_TIMEOUT`]).
    fn eval(&self, label: &str, js: String) -> Pin<Box<dyn Future<Output = Option<String>> + Send + '_>>;
    /// Schedule destroying window `label`, if it exists. Called from `Drop`.
    fn close(&self, label: &str);
}

/// The app's hidden search windows.
struct TauriSurface(tauri::AppHandle);

impl SearchSurface for TauriSurface {
    fn open(&self, label: &str, url: tauri::Url) -> Result<(), String> {
        let app = self.0.clone();
        let label = label.to_string();
        self.0
            .run_on_main_thread(move || {
                if let Err(e) = tauri::WebviewWindowBuilder::new(&app, label, tauri::WebviewUrl::External(url))
                    .visible(false)
                    .build()
                {
                    tracing::warn!(error = %e, "web_search: webview build FAILED");
                }
            })
            .map_err(|e| format!("failed to schedule webview: {e}"))
    }

    fn eval(&self, label: &str, js: String) -> Pin<Box<dyn Future<Output = Option<String>> + Send + '_>> {
        Box::pin(eval_once(&self.0, label.to_string(), js))
    }

    fn close(&self, label: &str) {
        use tauri::Manager;
        let app = self.0.clone();
        let label = label.to_string();
        let _ = self.0.run_on_main_thread(move || {
            if let Some(w) = app.get_webview_window(&label) {
                let _ = w.destroy();
            }
        });
    }
}

/// Run a single `eval_with_callback` round-trip on search window `label`,
/// awaiting the JSON result (or `None` on timeout / missing webview).
async fn eval_once(app: &tauri::AppHandle, label: String, js: String) -> Option<String> {
    use tauri::Manager;
    let (tx, rx) = oneshot::channel::<String>();
    let slot = Arc::new(Mutex::new(Some(tx)));
    let app_e = app.clone();
    let slot_cb = Arc::clone(&slot);
    let scheduled = app.run_on_main_thread(move || {
        match app_e.get_webview_window(&label) {
            Some(wv) => {
                let slot_inner = Arc::clone(&slot_cb);
                let r = wv.eval_with_callback(js, move |json| {
                    if let Some(tx) = slot_inner.lock().unwrap().take() {
                        let _ = tx.send(json);
                    }
                });
                if r.is_err() {
                    if let Some(tx) = slot_cb.lock().unwrap().take() {
                        let _ = tx.send(String::new());
                    }
                }
            }
            None => {
                if let Some(tx) = slot_cb.lock().unwrap().take() {
                    let _ = tx.send(String::new());
                }
            }
        }
    });
    if scheduled.is_err() {
        return None;
    }
    match tokio::time::timeout(EVAL_TIMEOUT, rx).await {
        Ok(Ok(json)) => Some(json),
        _ => None,
    }
}

/// Closes its window when dropped: at the end of an engine attempt, and when
/// the search future is dropped mid-attempt.
struct CloseOnDrop<'a> {
    surface: &'a dyn SearchSurface,
    label: String,
}

impl Drop for CloseOnDrop<'_> {
    fn drop(&mut self) {
        self.surface.close(&self.label);
    }
}

/// Try one engine: build a hidden webview of its own at the results URL, poll
/// the DOM via `eval_with_callback` until results appear / CAPTCHA / deadline,
/// then ALWAYS destroy the webview. `Ok(hits)` (possibly empty), or `Err` for
/// CAPTCHA/timeout. Nothing logged here names the URL (it carries the query).
async fn try_engine(surface: &dyn SearchSurface, engine: &str, url: String, js: String) -> Result<Vec<Hit>, String> {
    let parsed = tauri::Url::parse(&url).map_err(|_| {
        tracing::warn!(engine, "web_search: bad engine URL");
        "bad engine URL".to_string()
    })?;
    let label = format!("{SEARCH_WEBVIEW_PREFIX}{}", NEXT_WINDOW.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
    surface.open(&label, parsed)?;
    let window = CloseOnDrop { surface, label };
    tracing::info!(engine, "web_search: hidden webview requested");

    let deadline = Instant::now() + PER_ENGINE_DEADLINE;
    let outcome: Result<Vec<Hit>, String> = loop {
        tokio::time::sleep(POLL_INTERVAL).await;
        if let Some(json) = surface.eval(&window.label, js.clone()).await {
            if let Ok(parsed) = serde_json::from_str::<ExtractResult>(&json) {
                if let Some(e) = parsed.error {
                    break Err(e);
                }
                if let Some(hits) = parsed.results {
                    if !hits.is_empty() {
                        break Ok(hits);
                    }
                }
            }
        }
        if Instant::now() >= deadline {
            break Err("timeout".to_string());
        }
    };
    // Always destroy the hidden webview (the guard), now.
    drop(window);
    outcome
}

/// Build the engine try-order: a valid `preferred` engine goes first, then the
/// rest of the default cascade as fallback. Unknown / `auto` / `None` → default.
fn engine_order(preferred: Option<&str>) -> Vec<&'static Engine> {
    match preferred {
        Some(sel) if sel != "auto" && ENGINES.iter().any(|e| e.name == sel) => {
            let mut v: Vec<&Engine> = ENGINES.iter().filter(|e| e.name == sel).collect();
            v.extend(ENGINES.iter().filter(|e| e.name != sel));
            v
        }
        _ => ENGINES.iter().collect(),
    }
}

/// True for navigational junk that isn't a real search result — a bare engine
/// name as the title (e.g. "Google"), or a URL that is the engine's own
/// homepage root. These slip past the title-filter (they have a title) on
/// sparse/nonsense queries. Precise on purpose: only the bare engine root is
/// dropped, never a real page on the same host (developers.google.com, etc.).
fn is_junk(hit: &Hit) -> bool {
    let title = hit.title.trim().to_lowercase();
    if matches!(
        title.as_str(),
        "google" | "bing" | "startpage" | "duckduckgo" | "yahoo" | "yahoo!"
    ) {
        return true;
    }
    let url = hit.url.trim().trim_end_matches('/').to_lowercase();
    matches!(
        url.as_str(),
        "https://www.google.com"
            | "https://google.com"
            | "https://www.bing.com"
            | "https://bing.com"
            | "https://www.startpage.com"
            | "https://startpage.com"
            | "https://duckduckgo.com"
            | "https://www.duckduckgo.com"
    )
}

/// Run a web search across the engine cascade. `engine` optionally names a
/// preferred engine to try first (still falling back to the rest). Returns the
/// first engine's non-empty results; if all CAPTCHA / time out / return
/// nothing, returns the last failure.
pub async fn run_search(
    app: tauri::AppHandle,
    query: &str,
    num_results: Option<usize>,
    engine: Option<String>,
) -> Result<Vec<Hit>, String> {
    run_search_on(&TauriSurface(app), query, num_results, engine).await
}

/// [`run_search`] on any surface.
pub(crate) async fn run_search_on(
    surface: &dyn SearchSurface,
    query: &str,
    num_results: Option<usize>,
    engine: Option<String>,
) -> Result<Vec<Hit>, String> {
    // Serialize: one search (one hidden webview) at a time.
    let _permit = SEARCH_PERMIT
        .acquire()
        .await
        .map_err(|_| "search permit closed".to_string())?;

    let mut failures: Vec<String> = Vec::new();
    for engine in engine_order(engine.as_deref()) {
        match try_engine(surface, engine.name, (engine.url)(query), (engine.extract)()).await {
            Ok(hits) => {
                // Drop navigational junk (engine homepages etc.) before deciding
                // whether this engine actually produced results.
                let hits: Vec<Hit> = hits.into_iter().filter(|h| !is_junk(h)).collect();
                if !hits.is_empty() {
                    tracing::info!(engine = engine.name, count = hits.len(), "web_search: results");
                    let mut hits = hits;
                    if let Some(n) = num_results {
                        hits.truncate(n);
                    }
                    return Ok(hits);
                }
                failures.push(format!("{}: empty", engine.name));
                tracing::info!(engine = engine.name, "web_search: empty, trying next engine");
            }
            Err(e) => {
                failures.push(format!("{}: {e}", engine.name));
                tracing::info!(engine = engine.name, error = %e, "web_search: failed, trying next engine");
            }
        }
    }
    Err(format!("no results (tried {})", failures.join(" → ")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_query_percent_encodes_reserved() {
        assert_eq!(encode_query("rust programming"), "rust%20programming");
        assert_eq!(encode_query("a+b&c"), "a%2Bb%26c");
        assert_eq!(encode_query("plain-text_1.0~"), "plain-text_1.0~");
    }

    #[test]
    fn engine_urls_encode_query() {
        assert!(google_url("hello world").starts_with("https://www.google.com/search?q=hello%20world"));
        assert!(startpage_url("hello world").starts_with("https://www.startpage.com/sp/search?query=hello%20world"));
        assert!(bing_url("hello world").starts_with("https://www.bing.com/search?q=hello%20world"));
    }

    #[test]
    fn default_cascade_order_is_google_startpage_bing() {
        let names: Vec<&str> = ENGINES.iter().map(|e| e.name).collect();
        assert_eq!(names, vec!["google", "startpage", "bing"]);
        assert_eq!(ENGINE_NAMES, names.as_slice());
    }

    #[test]
    fn engine_order_puts_preferred_first_then_fallback() {
        let order: Vec<&str> = engine_order(Some("bing")).iter().map(|e| e.name).collect();
        assert_eq!(order, vec!["bing", "google", "startpage"]);
        // unknown / auto / none fall back to default order
        let dflt: Vec<&str> = engine_order(Some("auto")).iter().map(|e| e.name).collect();
        assert_eq!(dflt, vec!["google", "startpage", "bing"]);
        assert_eq!(engine_order(Some("nope")).len(), 3);
        assert_eq!(engine_order(None).len(), 3);
    }

    #[test]
    fn extraction_js_is_sync_no_ipc() {
        for js in [google_extract(), startpage_extract(), bing_extract()] {
            assert!(js.contains("captcha")); // shared CAPTCHA detection
            assert!(js.contains("results:")); // returns {results:[...]}
            assert!(js.contains("title")); // title-filtered
            assert!(!js.contains("__TAURI_INTERNALS__"));
            assert!(!js.contains("invoke"));
        }
        assert!(bing_extract().contains("li.b_algo"));
        assert!(google_extract().contains("h3"));
        assert!(startpage_extract().contains("w-gl__result"));
    }

    #[test]
    fn extract_result_parses_results_and_error() {
        let r: ExtractResult =
            serde_json::from_str(r#"{"results":[{"title":"t","url":"u","snippet":"s"}]}"#).unwrap();
        assert_eq!(r.results.unwrap().len(), 1);
        let e: ExtractResult = serde_json::from_str(r#"{"error":"captcha"}"#).unwrap();
        assert_eq!(e.error.unwrap(), "captcha");
    }

    fn hit(title: &str, url: &str) -> Hit {
        Hit { title: title.into(), url: url.into(), snippet: String::new() }
    }

    /// A fake app: hidden windows by label, each showing the page it was
    /// opened at. A page whose URL holds `hang` never answers a DOM read.
    #[derive(Default)]
    struct FakeSurface {
        windows: Mutex<std::collections::HashMap<String, String>>,
        opened: Mutex<Vec<String>>,
    }

    impl SearchSurface for FakeSurface {
        fn open(&self, label: &str, url: tauri::Url) -> Result<(), String> {
            let mut windows = self.windows.lock().unwrap();
            if windows.contains_key(label) {
                return Err("a window with that label exists".into());
            }
            windows.insert(label.into(), url.to_string());
            self.opened.lock().unwrap().push(label.into());
            Ok(())
        }

        fn eval(&self, label: &str, _js: String) -> Pin<Box<dyn Future<Output = Option<String>> + Send + '_>> {
            let url = self.windows.lock().unwrap().get(label).cloned();
            Box::pin(async move {
                let url = url?;
                if url.contains("hang") {
                    std::future::pending::<()>().await;
                }
                let q = url.split("q=").nth(1)?.split('&').next()?.to_string();
                Some(serde_json::json!({"results": [{"title": format!("About {q}"), "url": format!("https://example.com/{q}"), "snippet": ""}]}).to_string())
            })
        }

        fn close(&self, label: &str) {
            self.windows.lock().unwrap().remove(label);
        }
    }

    /// EYES-2 (slice 1b H): a search its caller drops mid-way closes its
    /// window, and the next search reads a window of its own — never the
    /// dropped one's page.
    #[tokio::test]
    async fn a_search_dropped_midway_closes_its_window_and_the_next_reads_its_own() {
        let surface = FakeSurface::default();
        let dropped = tokio::time::timeout(Duration::from_secs(2), run_search_on(&surface, "hang", None, None)).await;
        assert!(dropped.is_err(), "the first search was cut off by its caller");
        assert!(surface.windows.lock().unwrap().is_empty(), "its window was closed when it was dropped");
        let hits = run_search_on(&surface, "fresh", None, None).await.unwrap();
        assert_eq!(hits[0].title, "About fresh");
        assert!(surface.windows.lock().unwrap().is_empty(), "the finished search closed its window too");
        let opened = surface.opened.lock().unwrap().clone();
        assert_eq!(opened.len(), 2);
        assert_ne!(opened[0], opened[1], "each attempt has a window of its own");
    }

    #[test]
    fn is_junk_drops_engine_nav_links_keeps_real_results() {
        assert!(is_junk(&hit("Google", "https://www.google.com/")));
        assert!(is_junk(&hit("Bing", "https://www.bing.com")));
        assert!(is_junk(&hit("Some Page", "https://startpage.com/"))); // bare engine root URL
        // real results — including real pages on an engine's own host — are kept
        assert!(!is_junk(&hit("Tokio - An asynchronous Rust runtime", "https://tokio.rs/")));
        assert!(!is_junk(&hit("Google Maps Platform", "https://developers.google.com/maps")));
        assert!(!is_junk(&hit("Comprehensive Rust", "https://google.github.io/comprehensive-rust/")));
    }
}
