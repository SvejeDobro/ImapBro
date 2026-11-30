//! A message shown as its sender laid it out, in the system's web view.
//!
//! The web view is the one part of the app that understands real mail HTML:
//! tables, style sheets, background colours. It is also a browser, so it is
//! kept on a short leash:
//!
//! - scripting is off, and the HTML is cleaned first
//!   (`message::styled_html`);
//! - the page and its pictures are served from memory under an address of
//!   our own, and a Content-Security-Policy lets the page load pictures from
//!   that address and nothing else, so it cannot reach the internet whatever
//!   its styling says;
//! - it cannot go anywhere: a click on a link is handed to the app, which
//!   opens the system browser, and downloads are refused.

use std::borrow::Cow;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use futures::channel::mpsc::UnboundedSender;
use gpui_kit::{AppContext as _, Context, Entity, Window};
use gpui_webview::WebView;
use wry::http::{Request, Response, header};
use wry::{NewWindowResponse, WebContext, WebViewBuilder, WebViewBuilderExtWindows as _};

const SCHEME: &str = "imapbro";

/// Where the web view finds the page. On Windows a custom scheme is reached
/// through an `http` address made of its name.
#[cfg(target_os = "windows")]
const BASE: &str = "http://imapbro.message/";
#[cfg(not(target_os = "windows"))]
const BASE: &str = "imapbro://message/";

const POLICY: &str = "default-src 'none'; img-src 'self'; style-src 'unsafe-inline'";

/// What the page looks like before the message's own styling has its say.
const BASE_STYLE: &str = "<style>html{background:#fff}body{margin:20px 24px;color:#1b1b1b;\
    font:14px/1.45 'IBM Plex Sans','Segoe UI',sans-serif;overflow-wrap:anywhere}\
    img{max-width:100%;height:auto}a{color:#2f5fd0}</style>";

/// A picture the page may show.
pub struct Picture {
    /// What the message calls it: `cid:…` or an internet address.
    pub address: String,
    pub content_type: String,
    pub data: Vec<u8>,
}

/// What the web view is being served.
#[derive(Default)]
struct Served {
    html: String,
    pictures: Vec<(String, Vec<u8>)>,
}

/// The web view and what it shows.
pub struct MessagePage {
    pub view: Entity<WebView>,
    served: Arc<Mutex<Served>>,
    /// Makes every page's address new, so nothing is shown from a cache.
    counter: AtomicU64,
    /// Keeps the web view's data folder registered while it lives.
    _context: WebContext,
}

impl MessagePage {
    /// Builds the web view inside `window`. Links the user clicks are sent to
    /// `links`. Fails where the system has no web view; the caller then falls
    /// back to the simple drawing.
    pub fn new<T: 'static>(
        data_dir: PathBuf,
        links: UnboundedSender<String>,
        window: &mut Window,
        cx: &mut Context<T>,
    ) -> Result<Self, String> {
        let served: Arc<Mutex<Served>> = Arc::default();
        let mut context = WebContext::new(Some(data_dir));
        let pages = served.clone();
        let clicked = links.clone();
        let builder = WebViewBuilder::new_with_web_context(&mut context)
            .with_javascript_disabled()
            .with_devtools(false)
            .with_clipboard(false)
            .with_incognito(true)
            .with_default_context_menus(false)
            .with_browser_accelerator_keys(false)
            .with_custom_protocol(SCHEME.to_owned(), move |_, request| serve(&pages, &request))
            .with_navigation_handler(move |url| {
                if url.starts_with(BASE) || url == "about:blank" {
                    return true;
                }
                let _ = clicked.unbounded_send(url);
                false
            })
            .with_new_window_req_handler(move |url, _| {
                let _ = links.unbounded_send(url);
                NewWindowResponse::Deny
            })
            .with_download_started_handler(|_, _| false);
        let webview =
            WebView::build(builder, window, cx).map_err(|error| format!("web view: {error}"))?;
        // Nothing to show yet, and a visible native view covers the window.
        let _ = webview.set_visible(false);
        Ok(Self {
            view: cx.new(|_| webview),
            served,
            counter: AtomicU64::new(0),
            _context: context,
        })
    }

    /// Shows a message's HTML, already cleaned, with the pictures it may use.
    pub fn show<T: 'static>(&self, html: &str, pictures: Vec<Picture>, cx: &mut Context<T>) {
        let mut body = html.to_owned();
        let mut stored = Vec::with_capacity(pictures.len());
        // Longest first, so that one address that begins like another is
        // not cut in half.
        let mut pictures = pictures;
        pictures.sort_by_key(|picture| std::cmp::Reverse(picture.address.len()));
        for (index, picture) in pictures.into_iter().enumerate() {
            // The cleaned HTML writes addresses with `&` escaped.
            let escaped = picture.address.replace('&', "&amp;");
            body = body.replace(&escaped, &format!("{BASE}p/{index}"));
            stored.push((picture.content_type, picture.data));
        }
        let page = format!(
            "<!doctype html><html><head><meta charset=\"utf-8\">{BASE_STYLE}</head>\
             <body>{body}</body></html>"
        );
        if let Ok(mut served) = self.served.lock() {
            served.html = page;
            served.pictures = stored;
        }
        let number = self.counter.fetch_add(1, Ordering::Relaxed);
        self.view
            .update(cx, |view, _| view.load_url(&format!("{BASE}m/{number}")));
    }

    /// The page the web view was last handed and how many pictures go
    /// with it, for the test driver.
    #[cfg(feature = "test-driver")]
    pub fn shown(&self) -> (String, usize) {
        self.served
            .lock()
            .map(|served| (served.html.clone(), served.pictures.len()))
            .unwrap_or_default()
    }

    /// Shows or hides the native view. Hidden, it keeps its page.
    pub fn set_visible<T: 'static>(&self, visible: bool, cx: &mut Context<T>) {
        self.view.update(cx, |view, _| {
            if view.visible() != visible {
                let _ = view.set_visible(visible);
            }
        });
    }
}

fn serve(served: &Mutex<Served>, request: &Request<Vec<u8>>) -> Response<Cow<'static, [u8]>> {
    let path = request.uri().path();
    let found = served.lock().ok().and_then(|served| {
        if path.starts_with("/m/") {
            return Some((
                "text/html; charset=utf-8".to_owned(),
                served.html.clone().into_bytes(),
            ));
        }
        let index: usize = path.strip_prefix("/p/")?.parse().ok()?;
        served.pictures.get(index).cloned()
    });
    let response = Response::builder()
        .header(header::CONTENT_SECURITY_POLICY, POLICY)
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff");
    let built = match found {
        Some((content_type, data)) => response
            .header(header::CONTENT_TYPE, content_type)
            .body(Cow::Owned(data)),
        None => response.status(404).body(Cow::Borrowed(&[][..])),
    };
    built.unwrap_or_else(|_| Response::new(Cow::Borrowed(&[][..])))
}

#[cfg(test)]
mod tests {
    use super::{Request, Served, serve};
    use std::sync::Mutex;

    #[test]
    fn the_page_and_its_pictures_are_served_under_a_policy_and_nothing_else_is() {
        let served = Mutex::new(Served {
            html: "<p>Pozdrav</p>".to_owned(),
            pictures: vec![("image/png".to_owned(), vec![1, 2, 3])],
        });
        let get = |path: &str| {
            let request = Request::builder()
                .uri(format!("http://imapbro.message{path}"))
                .body(Vec::new())
                .unwrap();
            serve(&served, &request)
        };

        let page = get("/m/7");
        assert_eq!(page.status(), 200);
        assert_eq!(page.body().as_ref(), b"<p>Pozdrav</p>");
        let policy = page.headers()["content-security-policy"].to_str().unwrap();
        assert!(policy.starts_with("default-src 'none'"));

        let picture = get("/p/0");
        assert_eq!(picture.headers()["content-type"], "image/png");
        assert_eq!(picture.body().as_ref(), [1, 2, 3]);

        assert_eq!(get("/p/1").status(), 404);
        assert_eq!(get("/etc/passwd").status(), 404);
    }
}
