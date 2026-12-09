//! Turns an HTML page into readable text for the model.
//!
//! This is a small tolerant scanner, not a full parser. It drops scripts, styles, menus,
//! footers, forms and other page furniture, keeps headings, paragraphs, list items and
//! code blocks, decodes entities, and prefers the `main` or `article` part of a page when
//! there is one. Broken markup is fine: anything it cannot read is treated as text.

/// What was found on a page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page {
    pub title: String,
    pub text: String,
}

/// Tags whose whole content is dropped, up to the matching close tag.
const RAW_DROP: &[&str] = &[
    "script", "style", "noscript", "svg", "template", "iframe", "object", "canvas", "head", "title",
];
/// Tags whose content is dropped, keeping track of nesting.
const REGION_DROP: &[&str] = &["nav", "footer", "aside", "form", "dialog", "select"];
/// Tags that start a new line.
const BLOCK: &[&str] = &[
    "p",
    "div",
    "section",
    "article",
    "main",
    "br",
    "hr",
    "ul",
    "ol",
    "li",
    "tr",
    "table",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "pre",
    "blockquote",
    "dl",
    "dt",
    "dd",
    "figure",
    "figcaption",
    "details",
    "summary",
    "address",
    "caption",
    "header",
];
/// Tags that also get a blank line around them.
const PARAGRAPH: &[&str] = &[
    "p",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "pre",
    "blockquote",
    "table",
    "ul",
    "ol",
    "section",
    "article",
];

/// Extracts the title and the readable text of a page.
pub fn extract(html: &str) -> Page {
    let lower = html.to_ascii_lowercase();
    let title = title_of(html, &lower);
    let whole = walk(html, &lower);
    let narrowed = narrow(html, &lower)
        .map(|(start, end)| walk(&html[start..end], &lower[start..end]))
        .filter(|text| text.chars().count() >= 200);
    Page {
        title,
        text: narrowed.unwrap_or(whole),
    }
}

/// The text of a fragment such as a link or a snippet, on one line.
pub fn inline_text(fragment: &str) -> String {
    let lower = fragment.to_ascii_lowercase();
    walk(fragment, &lower)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn title_of(html: &str, lower: &str) -> String {
    let Some(open) = lower.find("<title") else {
        return String::new();
    };
    let Some(gt) = lower[open..].find('>') else {
        return String::new();
    };
    let start = open + gt + 1;
    let end = lower[start..]
        .find("</title")
        // Without a closing tag, the first 300 bytes, cut where a character ends.
        .map_or_else(|| html.floor_char_boundary(start + 300), |n| start + n);
    decode_entities(&html[start..end])
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// The byte range of the `main` element, or of the articles, when the page has them.
fn narrow(html: &str, lower: &str) -> Option<(usize, usize)> {
    if let Some(open) = lower.find("<main") {
        let start = lower[open..].find('>').map(|n| open + n + 1)?;
        let end = lower[start..]
            .rfind("</main")
            .map_or(html.len(), |n| start + n);
        return Some((start, end));
    }
    let open = lower.find("<article")?;
    let start = lower[open..].find('>').map(|n| open + n + 1)?;
    let end = lower[start..]
        .rfind("</article")
        .map_or(html.len(), |n| start + n);
    Some((start, end))
}

/// Index of the `>` that ends the tag starting at `start`, skipping quoted values.
fn tag_end(bytes: &[u8], start: usize) -> usize {
    let mut quote: Option<u8> = None;
    let mut i = start + 1;
    while i < bytes.len() {
        let c = bytes[i];
        match quote {
            Some(q) => {
                if c == q {
                    quote = None;
                }
            }
            None => match c {
                b'"' | b'\'' if bytes[i - 1] == b'=' => quote = Some(c),
                b'>' => return i,
                _ => {}
            },
        }
        i += 1;
    }
    bytes.len().saturating_sub(1).max(start)
}

fn ensure_breaks(out: &mut String, wanted: usize) {
    if out.is_empty() {
        return;
    }
    while out.ends_with(' ') {
        out.pop();
    }
    let have = out.chars().rev().take_while(|c| *c == '\n').count();
    for _ in have..wanted {
        out.push('\n');
    }
}

fn push_text(out: &mut String, raw: &str, preformatted: bool) {
    let text = decode_entities(raw);
    if preformatted {
        out.push_str(&text);
        return;
    }
    for c in text.chars() {
        if c.is_whitespace() || c == '\u{a0}' {
            if !out.is_empty() && !out.ends_with(' ') && !out.ends_with('\n') {
                out.push(' ');
            }
        } else {
            out.push(c);
        }
    }
}

fn walk(s: &str, lower: &str) -> String {
    let bytes = s.as_bytes();
    let len = bytes.len();
    let mut out = String::new();
    let mut i = 0;
    let mut skip: Option<(String, usize)> = None;
    let mut pre = 0usize;
    while i < len {
        if bytes[i] != b'<' {
            let next = s[i..].find('<').map_or(len, |n| i + n);
            if skip.is_none() {
                push_text(&mut out, &s[i..next], pre > 0);
            }
            i = next;
            continue;
        }
        if lower[i..].starts_with("<!--") {
            i = lower[i + 4..].find("-->").map_or(len, |n| i + 4 + n + 3);
            continue;
        }
        let looks_like_tag = bytes
            .get(i + 1)
            .is_some_and(|c| c.is_ascii_alphabetic() || matches!(c, b'/' | b'!' | b'?'));
        if !looks_like_tag {
            if skip.is_none() {
                push_text(&mut out, "<", pre > 0);
            }
            i += 1;
            continue;
        }
        let end = tag_end(bytes, i);
        let inner = &lower[i + 1..end.max(i + 1)];
        let closing = inner.starts_with('/');
        let self_closing = inner.ends_with('/');
        let name: String = inner
            .trim_start_matches('/')
            .chars()
            .take_while(char::is_ascii_alphanumeric)
            .collect();
        i = (end + 1).min(len);
        if name.is_empty() {
            continue;
        }
        if let Some((skip_name, depth)) = skip.as_mut() {
            if name == *skip_name {
                if closing {
                    *depth -= 1;
                    if *depth == 0 {
                        skip = None;
                    }
                } else if !self_closing {
                    *depth += 1;
                }
            }
            continue;
        }
        if closing {
            if name == "pre" {
                pre = pre.saturating_sub(1);
            }
            if PARAGRAPH.contains(&name.as_str()) {
                ensure_breaks(&mut out, 2);
            } else if BLOCK.contains(&name.as_str()) {
                ensure_breaks(&mut out, 1);
            }
            continue;
        }
        if RAW_DROP.contains(&name.as_str()) {
            if !self_closing {
                let close = format!("</{name}");
                match lower[i..].find(&close) {
                    Some(n) => {
                        let at = i + n;
                        i = (tag_end(bytes, at) + 1).min(len);
                    }
                    None if name != "head" => i = len,
                    None => {}
                }
            }
            continue;
        }
        if REGION_DROP.contains(&name.as_str()) && !self_closing {
            skip = Some((name, 1));
            continue;
        }
        match name.as_str() {
            "br" => out.push('\n'),
            "li" => {
                ensure_breaks(&mut out, 1);
                out.push_str("* ");
            }
            "td" | "th" => {
                if !out.is_empty() && !out.ends_with('\n') && !out.ends_with(' ') {
                    out.push_str(" | ");
                }
            }
            "pre" => {
                ensure_breaks(&mut out, 2);
                pre += 1;
            }
            _ => {}
        }
        if name != "br" && name != "li" {
            if PARAGRAPH.contains(&name.as_str()) {
                ensure_breaks(&mut out, 2);
            } else if BLOCK.contains(&name.as_str()) {
                ensure_breaks(&mut out, 1);
            }
        }
    }
    tidy(&out)
}

/// Drops runs of blank lines and trailing spaces.
fn tidy(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut blank = 0;
    for line in text.lines() {
        let line = line.trim_end();
        if line.trim().is_empty() {
            blank += 1;
            continue;
        }
        if !out.is_empty() {
            out.push('\n');
            if blank > 0 {
                out.push('\n');
            }
        }
        blank = 0;
        out.push_str(line);
    }
    out
}

/// The value of an attribute in a tag's text, such as `href`.
pub fn attribute(tag: &str, name: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    let mut from = 0;
    while let Some(found) = lower[from..].find(name) {
        let at = from + found;
        from = at + name.len();
        let before_ok = at == 0
            || lower.as_bytes()[at - 1].is_ascii_whitespace()
            || lower.as_bytes()[at - 1] == b'"'
            || lower.as_bytes()[at - 1] == b'\'';
        if !before_ok {
            continue;
        }
        let rest = tag[from..].trim_start();
        let Some(rest) = rest.strip_prefix('=') else {
            continue;
        };
        let rest = rest.trim_start();
        let value = match rest.chars().next()? {
            q @ ('"' | '\'') => {
                let inner = &rest[1..];
                &inner[..inner.find(q)?]
            }
            _ => {
                let end = rest
                    .find(|c: char| c.is_whitespace() || c == '>')
                    .unwrap_or(rest.len());
                &rest[..end]
            }
        };
        return Some(decode_entities(value));
    }
    None
}

/// Decodes the common named entities and all numeric ones.
pub fn decode_entities(text: &str) -> String {
    if !text.contains('&') {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let decoded = rest[1..]
            .find(';')
            .filter(|n| *n <= 10)
            .and_then(|n| entity(&rest[1..1 + n]).map(|c| (c, n + 2)));
        match decoded {
            Some((c, used)) => {
                out.push(c);
                rest = &rest[used..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn entity(name: &str) -> Option<char> {
    if let Some(num) = name.strip_prefix('#') {
        let code = match num.strip_prefix(['x', 'X']) {
            Some(hex) => u32::from_str_radix(hex, 16).ok()?,
            None => num.parse().ok()?,
        };
        return char::from_u32(code);
    }
    Some(match name {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "nbsp" => ' ',
        "ndash" => '\u{2013}',
        "mdash" => '\u{2014}',
        "hellip" => '\u{2026}',
        "lsquo" => '\u{2018}',
        "rsquo" => '\u{2019}',
        "ldquo" => '\u{201c}',
        "rdquo" => '\u{201d}',
        "laquo" => '\u{ab}',
        "raquo" => '\u{bb}',
        "copy" => '\u{a9}',
        "reg" => '\u{ae}',
        "trade" => '\u{2122}',
        "middot" => '\u{b7}',
        "bull" => '\u{2022}',
        "times" => '\u{d7}',
        "deg" => '\u{b0}',
        "euro" => '\u{20ac}',
        "pound" => '\u{a3}',
        _ => return None,
    })
}

/// Decodes `%XX` escapes and `+` in a URL part.
pub fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok();
                match hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                    Some(b) => {
                        out.push(b);
                        i += 3;
                    }
                    None => {
                        out.push(b'%');
                        i += 1;
                    }
                }
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Encodes a value for a URL query string.
pub fn percent_encode(text: &str) -> String {
    let mut out = String::new();
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}
