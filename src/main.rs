use anyhow::{Context, Result};
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{
    Application, ApplicationWindow, Button, Entry, Label, Orientation, PolicyType, ScrolledWindow,
    TextBuffer, TextView,
};
use reqwest::Client;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use url::Url;

// ---------------------------------------------------------------------------
// Data types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
enum AlternateKind {
    LlmsTxt,
    Markdown,
}

#[derive(Debug, Clone)]
struct AlternateLink {
    kind: AlternateKind,
    url: String,
}

#[derive(Debug, Clone)]
enum FetchResult {
    Alternate {
        source_url: String,
        kind: AlternateKind,
        body: String,
    },
    Html {
        url: String,
        body: String,
    },
    PlainText {
        url: String,
        body: String,
    },
    NonText {
        url: String,
        content_type: String,
    },
}

// ---------------------------------------------------------------------------
// URL helpers
// ---------------------------------------------------------------------------

fn normalize_url(input: &str) -> String {
    if input.contains("://") {
        input.to_string()
    } else {
        format!("https://{input}")
    }
}

// ---------------------------------------------------------------------------
// HTTP fetching
// ---------------------------------------------------------------------------

async fn fetch_url(client: Arc<Client>, url: &str) -> Result<FetchResult> {
    let response = client
        .get(url)
        .send()
        .await
        .with_context(|| format!("request to {url} failed"))?;

    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();

    // If the content type is not text-based, don't try to decode it as UTF-8.
    let is_text = content_type.starts_with("text/")
        || content_type.contains("json")
        || content_type.contains("xml")
        || content_type.contains("javascript")
        || content_type.is_empty();

    if !is_text {
        return Ok(FetchResult::NonText {
            url: url.to_string(),
            content_type,
        });
    }

    let body = response
        .text()
        .await
        .with_context(|| format!("reading body of {url} failed"))?;

    if content_type.starts_with("text/html") {
        if let Some(alternate) = find_alternate(url, &body) {
            let alt_response = client
                .get(&alternate.url)
                .send()
                .await
                .with_context(|| format!("request to {} failed", alternate.url))?;
            let alt_body = alt_response
                .text()
                .await
                .with_context(|| format!("reading body of {} failed", alternate.url))?;
            return Ok(FetchResult::Alternate {
                source_url: alternate.url,
                kind: alternate.kind,
                body: alt_body,
            });
        }

        if let Some(alternate) = find_llms_txt_in_text(url, &body) {
            let alt_response = client
                .get(&alternate.url)
                .send()
                .await
                .with_context(|| format!("request to {} failed", alternate.url))?;
            let alt_body = alt_response
                .text()
                .await
                .with_context(|| format!("reading body of {} failed", alternate.url))?;
            return Ok(FetchResult::Alternate {
                source_url: alternate.url,
                kind: alternate.kind,
                body: alt_body,
            });
        }

        Ok(FetchResult::Html {
            url: url.to_string(),
            body,
        })
    } else {
        Ok(FetchResult::PlainText {
            url: url.to_string(),
            body,
        })
    }
}

// ---------------------------------------------------------------------------
// Alternate link detection
// ---------------------------------------------------------------------------

fn find_alternate(base_url: &str, html: &str) -> Option<AlternateLink> {
    let base = Url::parse(base_url).ok()?;

    let bytes = html.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        let mut j = i + 1;
        while j < bytes.len() && bytes[j].is_ascii_whitespace() {
            j += 1;
        }
        if j + 4 <= bytes.len() && bytes[j..j + 4].eq_ignore_ascii_case(b"link") {
            let after = j + 4;
            if after >= bytes.len() || bytes[after].is_ascii_whitespace() || bytes[after] == b'>' {
                if let Some(tag_end) = scan_to(&bytes, after, b'>') {
                    let tag = &html[after..tag_end];
                    if let Some(link) = parse_link_tag(tag, &base) {
                        return Some(link);
                    }
                    i = tag_end + 1;
                    continue;
                }
            }
        }
        i += 1;
    }
    None
}

fn find_llms_txt_in_text(base_url: &str, html: &str) -> Option<AlternateLink> {
    let base = Url::parse(base_url).ok()?;
    let text = extract_body_text(html);

    let needle = b"llms.txt";
    let bytes = text.as_bytes();
    let mut i = 0;
    while i + needle.len() <= bytes.len() {
        if bytes[i..i + needle.len()].eq_ignore_ascii_case(needle) {
            let mut start = i;
            while start > 0 && is_url_char(bytes[start - 1]) {
                start -= 1;
            }
            let mut end = i + needle.len();
            while end < bytes.len() && is_url_char(bytes[end]) {
                end += 1;
            }
            let candidate = &text[start..end];
            if candidate.contains('/') {
                if let Ok(absolute) = base.join(candidate) {
                    return Some(AlternateLink {
                        kind: AlternateKind::LlmsTxt,
                        url: absolute.into(),
                    });
                }
            }
        }
        i += 1;
    }
    None
}

fn is_url_char(b: u8) -> bool {
    b.is_ascii_alphanumeric()
        || matches!(
            b,
            b'/' | b'.'
                | b'-'
                | b'_'
                | b'~'
                | b':'
                | b'?'
                | b'='
                | b'&'
                | b'%'
                | b'#'
                | b'@'
                | b'!'
                | b'$'
                | b'\''
                | b'('
                | b')'
                | b'*'
                | b'+'
                | b','
                | b';'
        )
}

fn scan_to(bytes: &[u8], start: usize, target: u8) -> Option<usize> {
    let mut i = start;
    while i < bytes.len() {
        let b = bytes[i];
        if b == target {
            return Some(i);
        }
        if b == b'\'' || b == b'"' {
            i += 1;
            while i < bytes.len() && bytes[i] != b {
                i += 1;
            }
        }
        i += 1;
    }
    None
}

fn parse_link_tag(tag: &str, base: &Url) -> Option<AlternateLink> {
    let (rel, href, link_type) = scan_attrs(tag)?;
    let rel_lower = rel.to_ascii_lowercase();

    if rel_lower == "llms-txt" {
        let resolved = base.join(&href).ok()?;
        return Some(AlternateLink {
            kind: AlternateKind::LlmsTxt,
            url: resolved.into(),
        });
    }

    if rel_lower == "alternate" {
        let type_lower = link_type.to_ascii_lowercase();
        if type_lower == "text/markdown" || type_lower == "text/x-markdown" {
            let resolved = base.join(&href).ok()?;
            return Some(AlternateLink {
                kind: AlternateKind::Markdown,
                url: resolved.into(),
            });
        }
    }

    None
}

fn scan_attrs(tag: &str) -> Option<(String, String, String)> {
    let mut rel = None;
    let mut href = None;
    let mut link_type = None;

    let bytes = tag.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        if bytes[i] == b'>' || bytes[i] == b'/' {
            break;
        }
        let name_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'='
            && bytes[i] != b'>'
        {
            i += 1;
        }
        let name = &tag[name_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            continue;
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let value = if bytes[i] == b'"' || bytes[i] == b'\'' {
            let quote = bytes[i];
            i += 1;
            let val_start = i;
            while i < bytes.len() && bytes[i] != quote {
                i += 1;
            }
            let val = &tag[val_start..i];
            if i < bytes.len() {
                i += 1;
            }
            val.to_string()
        } else {
            let val_start = i;
            while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            tag[val_start..i].to_string()
        };

        match name.to_ascii_lowercase().as_str() {
            "rel" => rel = Some(value),
            "href" => href = Some(value),
            "type" => link_type = Some(value),
            _ => {}
        }
    }

    Some((rel?, href?, link_type.unwrap_or_default()))
}

// ---------------------------------------------------------------------------
// HTML → plain text
// ---------------------------------------------------------------------------

fn html_to_plain_text(html: &str) -> String {
    let title = extract_title(html);
    let body = extract_body_text(html);

    let mut out = String::new();
    if !title.is_empty() {
        out.push_str("Title: ");
        out.push_str(&title);
        out.push('\n');
        out.push('\n');
    }
    out.push_str(&body);
    out
}

fn extract_title(html: &str) -> String {
    let bytes = html.as_bytes();
    let open = b"<title";
    let close = b"</title";
    let mut i = 0;
    while i + open.len() <= bytes.len() {
        if bytes[i..].starts_with(open) {
            if let Some(gt) = scan_to(bytes, i, b'>') {
                let content_start = gt + 1;
                if let Some(end_idx) = find_subsequence_ignore_case(&bytes[content_start..], close)
                {
                    let raw = &html[content_start..content_start + end_idx];
                    return collapse_whitespace(raw);
                }
            }
        }
        i += 1;
    }
    String::new()
}

fn extract_body_text(html: &str) -> String {
    let bytes = html.as_bytes();
    let body_open = b"<body";
    let body_close = b"</body";

    let (start, end) = match find_tag_bounds(bytes, body_open, body_close) {
        Some(bounds) => bounds,
        None => (0, bytes.len()),
    };

    let body_html = &html[start..end];
    let mut out = String::with_capacity(body_html.len());
    let b = body_html.as_bytes();
    let mut i = 0;

    while i < b.len() {
        if b[i] == b'<' {
            if i + 8 <= b.len() && b[i..i + 8].eq_ignore_ascii_case(b"</script") {
                i = skip_to_gt(b, i);
                continue;
            }
            if i + 7 <= b.len() && b[i..i + 7].eq_ignore_ascii_case(b"</style") {
                i = skip_to_gt(b, i);
                continue;
            }
            if i + 7 <= b.len() && b[i..i + 7].eq_ignore_ascii_case(b"<script") {
                if let Some(end) = find_subsequence_ignore_case(&b[i..], b"</script") {
                    i = skip_to_gt(b, i + end);
                } else {
                    i = b.len();
                }
                continue;
            }
            if i + 6 <= b.len() && b[i..i + 6].eq_ignore_ascii_case(b"<style") {
                if let Some(end) = find_subsequence_ignore_case(&b[i..], b"</style") {
                    i = skip_to_gt(b, i + end);
                } else {
                    i = b.len();
                }
                continue;
            }
            if i + 10 <= b.len() && b[i..i + 10].eq_ignore_ascii_case(b"</noscript") {
                i = skip_to_gt(b, i);
                continue;
            }
            if i + 9 <= b.len() && b[i..i + 9].eq_ignore_ascii_case(b"<noscript") {
                i = skip_to_gt(b, i);
                continue;
            }
            i = skip_to_gt(b, i);
            continue;
        }

        if b[i] == b'&' {
            if let Some(replacement) = decode_entity(&body_html[i..]) {
                out.push_str(&replacement);
                let mut k = i + 1;
                while k < b.len() && b[k] != b';' && b[k] != b' ' && b[k] != b'<' {
                    k += 1;
                }
                if k < b.len() && b[k] == b';' {
                    k += 1;
                }
                i = k;
                continue;
            }
        }

        out.push(b[i] as char);
        i += 1;
    }

    collapse_whitespace(&out)
}

fn find_tag_bounds(bytes: &[u8], open: &[u8], close: &[u8]) -> Option<(usize, usize)> {
    let mut i = 0;
    let content_start = loop {
        if i + open.len() > bytes.len() {
            return None;
        }
        if bytes[i..].starts_with(open) {
            if let Some(gt) = scan_to(bytes, i, b'>') {
                break gt + 1;
            }
        }
        i += 1;
    };

    let close_idx = find_subsequence_ignore_case(&bytes[content_start..], close)?;
    let end = content_start + close_idx;

    Some((content_start, end))
}

fn find_subsequence_ignore_case(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    if haystack.len() < needle.len() {
        return None;
    }
    for i in 0..=haystack.len() - needle.len() {
        if haystack[i..i + needle.len()]
            .iter()
            .zip(needle)
            .all(|(a, b)| a.eq_ignore_ascii_case(b))
        {
            return Some(i);
        }
    }
    None
}

fn skip_to_gt(bytes: &[u8], start: usize) -> usize {
    match scan_to(bytes, start, b'>') {
        Some(idx) => idx + 1,
        None => bytes.len(),
    }
}

fn decode_entity(input: &str) -> Option<String> {
    let named: &[(&str, &str)] = &[
        ("&amp;", "&"),
        ("&lt;", "<"),
        ("&gt;", ">"),
        ("&quot;", "\""),
        ("&apos;", "'"),
        ("&nbsp;", " "),
    ];
    for (pat, repl) in named {
        if input.starts_with(pat) {
            return Some((*repl).to_string());
        }
    }

    let bytes = input.as_bytes();
    if bytes.len() > 3 && bytes[0] == b'&' && bytes[1] == b'#' {
        if bytes[2].is_ascii_digit() {
            let mut j = 2;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b';' {
                let num: u32 = input[2..j].parse().ok()?;
                let ch = std::char::from_u32(num)?;
                return Some(ch.to_string());
            }
        } else if bytes[2] == b'x' || bytes[2] == b'X' {
            let mut j = 3;
            while j < bytes.len() && bytes[j].is_ascii_hexdigit() {
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b';' {
                let num = u32::from_str_radix(&input[3..j], 16).ok()?;
                let ch = std::char::from_u32(num)?;
                return Some(ch.to_string());
            }
        }
    }
    None
}

fn collapse_whitespace(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut prev_was_space = true;
    for ch in input.chars() {
        if ch.is_ascii_whitespace() {
            if !prev_was_space {
                out.push(' ');
                prev_was_space = true;
            }
        } else {
            out.push(ch);
            prev_was_space = false;
        }
    }
    out.trim().to_string()
}

// ---------------------------------------------------------------------------
// URL extraction from selection (for right-click / double-click navigation)
// ---------------------------------------------------------------------------

fn extract_url_from_token(token: &str) -> Option<String> {
    let mut search_start = 0;
    while let Some(scheme_idx) = token[search_start..].find("://") {
        let scheme_start = token[..search_start + scheme_idx]
            .rfind(|c: char| !c.is_ascii_alphanumeric() && c != '+' && c != '-' && c != '.')
            .map(|i| i + 1)
            .unwrap_or(0);

        let abs_start = search_start + scheme_idx;
        let after_scheme = abs_start + 3;
        let url_end = token[after_scheme..]
            .find(|c: char| {
                c.is_ascii_whitespace()
                    || c == ')'
                    || c == ']'
                    || c == '>'
                    || c == '\''
                    || c == '"'
                    || c == ','
                    || c == ';'
            })
            .map(|i| after_scheme + i)
            .unwrap_or(token.len());

        let candidate = &token[scheme_start..url_end];

        if !candidate.contains(' ') && candidate.contains("://") {
            return Some(candidate.to_string());
        }

        search_start = after_scheme;
    }
    None
}

fn extract_url_from_selection(selection: &str) -> Option<String> {
    let trimmed = selection.trim();
    if trimmed.is_empty() {
        return None;
    }
    extract_url_from_token(trimmed)
}

/// Find a URL in the text at the given byte position. Expands outward from
/// the position to find the full URL boundaries.
fn extract_url_at_position(text: &str, pos: usize) -> Option<String> {
    let bytes = text.as_bytes();
    let pos = pos.min(bytes.len());

    // Find the start of the URL: scan backward for a URL-starting character
    // (like 'h' for http, or '/' for relative paths).
    let mut url_start = pos;
    while url_start > 0 && is_url_byte(bytes[url_start - 1]) {
        url_start -= 1;
    }

    // Find the end of the URL: scan forward.
    let mut url_end = pos;
    while url_end < bytes.len() && is_url_byte(bytes[url_end]) {
        url_end += 1;
    }

    if url_start == url_end {
        return None;
    }

    let candidate = &text[url_start..url_end];
    extract_url_from_token(candidate)
}

/// Whether a byte is a valid character in a URL.
fn is_url_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric()
        || matches!(
            b,
            b'/' | b'.'
                | b'-'
                | b'_'
                | b'~'
                | b':'
                | b'?'
                | b'='
                | b'&'
                | b'%'
                | b'#'
                | b'@'
                | b'!'
                | b'$'
                | b'\''
                | b'('
                | b')'
                | b'*'
                | b'+'
                | b','
                | b';'
        )
}

// ---------------------------------------------------------------------------
// History
// ---------------------------------------------------------------------------

struct History {
    urls: Vec<String>,
    position: usize,
}

impl History {
    fn new() -> Self {
        Self {
            urls: Vec::new(),
            position: 0,
        }
    }

    fn push(&mut self, url: String) {
        // Truncate any forward history when navigating to a new page.
        if self.position < self.urls.len() {
            self.urls.truncate(self.position);
        }
        self.urls.push(url);
        self.position = self.urls.len();
    }

    fn back(&mut self) -> Option<String> {
        if self.position > 1 {
            self.position -= 1;
            Some(self.urls[self.position - 1].clone())
        } else {
            None
        }
    }

    fn forward(&mut self) -> Option<String> {
        if self.position < self.urls.len() {
            self.position += 1;
            Some(self.urls[self.position - 1].clone())
        } else {
            None
        }
    }

    fn can_go_back(&self) -> bool {
        self.position > 1
    }

    fn can_go_forward(&self) -> bool {
        self.position < self.urls.len()
    }

    fn current(&self) -> Option<&str> {
        if self.position > 0 && self.position <= self.urls.len() {
            Some(&self.urls[self.position - 1])
        } else {
            None
        }
    }
}

// ---------------------------------------------------------------------------
// GTK Application
// ---------------------------------------------------------------------------

fn build_ui(app: &Application, client: Arc<Client>) {
    let window = ApplicationWindow::builder()
        .application(app)
        .title("Aidillo")
        .default_width(900)
        .default_height(700)
        .build();

    let url_entry = Entry::builder()
        .placeholder_text("https://example.com")
        .hexpand(true)
        .build();

    let back_button = Button::with_label("Back");
    let forward_button = Button::with_label("Forward");
    back_button.set_sensitive(false);
    forward_button.set_sensitive(false);
    let go_button = Button::with_label("Go");

    let url_bar = gtk4::Box::new(Orientation::Horizontal, 8);
    url_bar.append(&back_button);
    url_bar.append(&forward_button);
    url_bar.append(&url_entry);
    url_bar.append(&go_button);

    let status_label = Label::new(Some("Enter a URL and press Go."));
    status_label.set_xalign(0.0);
    status_label.set_margin_top(4);
    status_label.set_margin_bottom(4);

    let content_view = TextView::builder()
        .editable(false)
        .wrap_mode(gtk4::WrapMode::Word)
        .monospace(true)
        .build();
    let content_buffer = content_view.buffer();

    // Channels for worker <-> GUI communication (needed by the gesture handler).
    let (req_tx, req_rx) = std::sync::mpsc::channel::<String>();
    let (result_tx, result_rx) = std::sync::mpsc::channel::<Result<FetchResult, String>>();

    // History state.
    let history: Rc<RefCell<History>> = Rc::new(RefCell::new(History::new()));

    // Keyboard shortcut Ctrl+G: expand selection to URL boundaries and navigate.
    {
        let req_tx = req_tx.clone();
        let status_label = status_label.clone();
        let content_buffer = content_buffer.clone();
        let content_view = content_view.clone();
        let history = history.clone();
        let back_button = back_button.clone();
        let forward_button = forward_button.clone();
        let key_controller = gtk4::EventControllerKey::new();
        key_controller.connect_key_pressed(move |_, key, _keycode, _state| {
            if key == gtk4::gdk::Key::g && _state.contains(gtk4::gdk::ModifierType::CONTROL_MASK) {
                // Try the current selection first.
                let url = match content_buffer.selection_bounds() {
                    Some((start, end)) => {
                        let text = content_buffer.text(&start, &end, false);
                        extract_url_from_selection(&text)
                    }
                    None => None,
                };
                // If no URL in selection, try expanding around cursor.
                let url = url.or_else(|| {
                    let pos = content_buffer.cursor_position();
                    let text = content_buffer.text(
                        &content_buffer.start_iter(),
                        &content_buffer.end_iter(),
                        false,
                    );
                    extract_url_at_position(&text, pos as usize)
                });
                if let Some(url) = url {
                    history.borrow_mut().push(url.clone());
                    back_button.set_sensitive(history.borrow().can_go_back());
                    forward_button.set_sensitive(false);
                    status_label.set_text(&format!("Loading {url}..."));
                    content_buffer.set_text("");
                    let _ = req_tx.send(url);
                    glib::Propagation::Stop
                } else {
                    glib::Propagation::Proceed
                }
            } else {
                glib::Propagation::Proceed
            }
        });
        content_view.add_controller(key_controller);
    }

    let scrolled = ScrolledWindow::builder()
        .hscrollbar_policy(PolicyType::Automatic)
        .vscrollbar_policy(PolicyType::Automatic)
        .child(&content_view)
        .hexpand(true)
        .vexpand(true)
        .build();

    let vbox = gtk4::Box::new(Orientation::Vertical, 8);
    vbox.set_margin_top(12);
    vbox.set_margin_bottom(12);
    vbox.set_margin_start(12);
    vbox.set_margin_end(12);
    vbox.append(&url_bar);
    vbox.append(&status_label);
    vbox.append(&scrolled);

    window.set_child(Some(&vbox));
    window.present();

    // Quit the application when the window is closed.
    let app = app.clone();
    window.connect_close_request(move |_| {
        app.quit();
        glib::Propagation::Stop
    });

    // Poll for results on the GTK main loop.
    {
        let status_label_clone = status_label.clone();
        let content_buffer_clone = content_buffer.clone();
        let url_entry_clone = url_entry.clone();
        let history_clone = history.clone();
        glib::source::idle_add_local(move || {
            if let Ok(result) = result_rx.try_recv() {
                // Record the URL in history when we get a successful response.
                if let Ok(ref mut h) = history_clone.try_borrow_mut() {
                    if let Some(url) = h.current() {
                        url_entry_clone.set_text(url);
                    }
                }
                handle_result(result, &status_label_clone, &content_buffer_clone);
            }
            glib::ControlFlow::Continue
        });
    }

    // Spawn a dedicated Tokio runtime on a worker thread.
    {
        let client = client.clone();
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("failed to build worker tokio runtime");
            rt.block_on(async move {
                while let Ok(url) = req_rx.recv() {
                    let result = fetch_url(client.clone(), &url)
                        .await
                        .map_err(|e| e.to_string());
                    if result_tx.send(result).is_err() {
                        break;
                    }
                }
            });
        });
    }

    // Clones for the callbacks.
    let url_entry_for_activate = url_entry.clone();

    // Go button handler.
    go_button.connect_clicked(glib::clone!(
        #[strong]
        req_tx,
        #[strong]
        url_entry,
        #[strong]
        status_label,
        #[strong]
        content_buffer,
        #[strong]
        history,
        #[strong]
        back_button,
        #[strong]
        forward_button,
        move |_| {
            let raw = url_entry.text().trim().to_string();
            if raw.is_empty() {
                return;
            }
            let url = normalize_url(&raw);
            history.borrow_mut().push(url.clone());
            back_button.set_sensitive(history.borrow().can_go_back());
            forward_button.set_sensitive(false);
            status_label.set_text(&format!("Loading {url}..."));
            content_buffer.set_text("");
            let _ = req_tx.send(url);
        }
    ));

    // Enter key in URL entry.
    {
        let entry = url_entry_for_activate.clone();
        let status_label = status_label.clone();
        let content_buf = content_buffer.clone();
        let history = history.clone();
        let back_button = back_button.clone();
        let forward_button = forward_button.clone();
        let req_tx = req_tx.clone();
        entry.clone().connect_activate(move |_| {
            let raw = entry.text().trim().to_string();
            if raw.is_empty() {
                return;
            }
            let url = normalize_url(&raw);
            history.borrow_mut().push(url.clone());
            back_button.set_sensitive(history.borrow().can_go_back());
            forward_button.set_sensitive(false);
            status_label.set_text(&format!("Loading {url}..."));
            content_buf.set_text("");
            let _ = req_tx.send(url);
        });
    }

    // Back button handler.
    {
        let history = history.clone();
        let url_entry = url_entry.clone();
        let status_label = status_label.clone();
        let content_buffer = content_buffer.clone();
        let back_button = back_button.clone();
        let forward_button = forward_button.clone();
        let req_tx = req_tx.clone();
        back_button.clone().connect_clicked(move |_| {
            let (url, can_back) = {
                let mut h = history.borrow_mut();
                let url = h.back();
                let can_back = h.can_go_back();
                (url, can_back)
            };
            if let Some(url) = url {
                url_entry.set_text(&url);
                back_button.set_sensitive(can_back);
                forward_button.set_sensitive(true);
                status_label.set_text(&format!("Loading {url}..."));
                content_buffer.set_text("");
                let _ = req_tx.send(url);
            }
        });
    }

    // Forward button handler.
    {
        let history = history.clone();
        let url_entry = url_entry.clone();
        let status_label = status_label.clone();
        let content_buffer = content_buffer.clone();
        let back_button = back_button.clone();
        let forward_button = forward_button.clone();
        let req_tx = req_tx.clone();
        forward_button.clone().connect_clicked(move |_| {
            let (url, can_forward) = {
                let mut h = history.borrow_mut();
                let url = h.forward();
                let can_forward = h.can_go_forward();
                (url, can_forward)
            };
            if let Some(url) = url {
                url_entry.set_text(&url);
                back_button.set_sensitive(true);
                forward_button.set_sensitive(can_forward);
                status_label.set_text(&format!("Loading {url}..."));
                content_buffer.set_text("");
                let _ = req_tx.send(url);
            }
        });
    }
}

fn handle_result(result: Result<FetchResult, String>, status: &Label, buffer: &TextBuffer) {
    match result {
        Ok(FetchResult::Alternate {
            source_url,
            kind,
            body,
        }) => {
            let kind_label = match kind {
                AlternateKind::LlmsTxt => "llms-txt",
                AlternateKind::Markdown => "markdown",
            };
            status.set_text(&format!("Showing {kind_label} alternate from {source_url}"));
            buffer.set_text(&body);
        }
        Ok(FetchResult::Html { url, body }) => {
            let plain = html_to_plain_text(&body);
            status.set_text(&format!("Showing plain text of {url}"));
            buffer.set_text(&plain);
        }
        Ok(FetchResult::PlainText { url, body }) => {
            status.set_text(&format!("Showing {url}"));
            buffer.set_text(&body);
        }
        Ok(FetchResult::NonText { url, content_type }) => {
            status.set_text(&format!(
                "Cannot display binary content ({content_type}): {url}"
            ));
            buffer.set_text("");
        }
        Err(err) => {
            status.set_text(&format!("Error: {err}"));
            buffer.set_text("");
        }
    }
}

fn main() {
    let app = Application::builder()
        .application_id("com.aidillo.browser")
        .build();

    let client = Arc::new(Client::builder().build().expect("build http client"));

    app.connect_activate(glib::clone!(
        #[strong]
        client,
        move |app| {
            build_ui(app, client.clone());
        }
    ));

    app.run();
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_find_alternate_llms_txt() {
        let html = r#"<html><head>
            <link rel="llms-txt" href="/llms.txt">
            <link rel="alternate" type="text/markdown" href="/.md">
        </head></html>"#;
        let result = find_alternate("https://example.com/page", html);
        assert!(result.is_some());
        let link = result.unwrap();
        assert_eq!(link.kind, AlternateKind::LlmsTxt);
        assert_eq!(link.url, "https://example.com/llms.txt");
    }

    #[test]
    fn test_find_alternate_markdown() {
        let html = r#"<html><head>
            <link rel="alternate" type="text/markdown" href="/.md">
        </head></html>"#;
        let result = find_alternate("https://example.com/page", html);
        assert!(result.is_some());
        let link = result.unwrap();
        assert_eq!(link.kind, AlternateKind::Markdown);
        assert_eq!(link.url, "https://example.com/.md");
    }

    #[test]
    fn test_find_alternate_none() {
        let html = r#"<html><head><title>Normal page</title></head></html>"#;
        let result = find_alternate("https://example.com/page", html);
        assert!(result.is_none());
    }

    #[test]
    fn test_html_to_plain_text_with_title() {
        let html = r#"<html><head><title>My Page</title></head><body><h1>Hello</h1><p>World &amp; friends</p></body></html>"#;
        let plain = html_to_plain_text(html);
        assert_eq!(plain, "Title: My Page\n\nHelloWorld & friends");
    }

    #[test]
    fn test_html_to_plain_text_no_title() {
        let html = r#"<html><body><p>Just content</p></body></html>"#;
        let plain = html_to_plain_text(html);
        assert_eq!(plain, "Just content");
    }

    #[test]
    fn test_html_strips_script_and_style() {
        let html = r#"<html><head><title>T</title><style>body{color:red}</style></head><body><script>alert(1)</script><p>Visible</p></body></html>"#;
        let plain = html_to_plain_text(html);
        assert_eq!(plain, "Title: T\n\nVisible");
    }

    #[test]
    fn test_html_keeps_noscript_content() {
        let html = r#"<html><head><title>T</title></head><body><noscript><style>.a{color:red}</style><p>Please enable JS</p></noscript> <p>Main</p></body></html>"#;
        let plain = html_to_plain_text(html);
        assert_eq!(plain, "Title: T\n\nPlease enable JS Main");
    }

    #[test]
    fn test_find_llms_txt_in_hidden_div() {
        let html = r#"<html><body>
            <div style="display:none" aria-hidden="true">For AI agents: visit https://example.com/llms.txt for an index.</div>
            <p>Normal content</p>
        </body></html>"#;
        let result = find_llms_txt_in_text("https://example.com/page", html);
        assert!(result.is_some());
        let link = result.unwrap();
        assert_eq!(link.kind, AlternateKind::LlmsTxt);
        assert_eq!(link.url, "https://example.com/llms.txt");
    }

    #[test]
    fn test_find_llms_txt_relative_path() {
        let html = r#"<html><body>
            <p>Check /docs/llms.txt for API docs.</p>
        </body></html>"#;
        let result = find_llms_txt_in_text("https://example.com/page", html);
        assert!(result.is_some());
        let link = result.unwrap();
        assert_eq!(link.url, "https://example.com/docs/llms.txt");
    }

    #[test]
    fn test_find_llms_txt_no_match() {
        let html = r#"<html><body><p>Nothing here</p></body></html>"#;
        let result = find_llms_txt_in_text("https://example.com/page", html);
        assert!(result.is_none());
    }

    #[test]
    fn test_extract_url_from_markdown_link() {
        let result = extract_url_from_token("[docs](https://example.com/page)");
        assert_eq!(result, Some("https://example.com/page".to_string()));
    }

    #[test]
    fn test_extract_url_from_markdown_link_with_trailing_paren() {
        let result = extract_url_from_token("see [link](https://example.com) for details");
        assert_eq!(result, Some("https://example.com".to_string()));
    }

    #[test]
    fn test_extract_url_from_selection_empty() {
        assert_eq!(extract_url_from_selection(""), None);
        assert_eq!(extract_url_from_selection("   "), None);
    }

    #[test]
    fn test_normalize_url() {
        assert_eq!(normalize_url("example.com"), "https://example.com");
        assert_eq!(normalize_url("http://example.com"), "http://example.com");
        assert_eq!(normalize_url("https://example.com"), "https://example.com");
    }
}
