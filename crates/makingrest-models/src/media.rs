//! Helpers for image parts, which arrive as `data:` or `https:` URLs.

/// An image split into its media type and base64 payload.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct InlineImage<'a> {
    pub mime: &'a str,
    pub base64: &'a str,
}

/// Splits a `data:<mime>;base64,<payload>` URL. Returns `None` for anything else.
pub(crate) fn parse_data_url(url: &str) -> Option<InlineImage<'_>> {
    let rest = url.strip_prefix("data:")?;
    let (meta, payload) = rest.split_once(',')?;
    let mime = meta.strip_suffix(";base64")?;
    if mime.is_empty() {
        return None;
    }
    Some(InlineImage {
        mime,
        base64: payload,
    })
}

/// Guesses a media type from the end of a URL, for APIs that want one with a link.
pub(crate) fn mime_from_url(url: &str) -> &'static str {
    let path = url
        .split(['?', '#'])
        .next()
        .unwrap_or(url)
        .to_ascii_lowercase();
    if path.ends_with(".jpg") || path.ends_with(".jpeg") {
        "image/jpeg"
    } else if path.ends_with(".gif") {
        "image/gif"
    } else if path.ends_with(".webp") {
        "image/webp"
    } else {
        "image/png"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_urls_split() {
        assert_eq!(
            parse_data_url("data:image/png;base64,iVBO"),
            Some(InlineImage {
                mime: "image/png",
                base64: "iVBO"
            })
        );
        assert_eq!(parse_data_url("https://example.com/a.png"), None);
        assert_eq!(parse_data_url("data:image/png,raw"), None);
    }

    #[test]
    fn mime_guesses() {
        assert_eq!(mime_from_url("https://x/y.JPG?s=1"), "image/jpeg");
        assert_eq!(mime_from_url("https://x/y"), "image/png");
    }
}
