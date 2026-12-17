//! The HTTP plumbing every provider shares: one JSON POST, with secrets kept out of
//! anything that could be printed.

use crate::ModelError;
use serde_json::Value;
use std::cell::Cell;
use std::fmt;
use std::io::{BufRead, BufReader, Read};
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// A stream reader that gives up once `limit` has passed since the reply last said
/// something: the stream loop sets `last_data` on each line that is more than filler.
struct Watched<R> {
    inner: R,
    last_data: Rc<Cell<Instant>>,
    limit: Duration,
}

impl<R: Read> Read for Watched<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.last_data.get().elapsed() > self.limit {
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        self.inner.read(buf)
    }
}

fn no_reply(limit: Duration) -> String {
    format!(
        "no reply after {}s: the provider sent nothing, or only keep-alive notes or blank space",
        limit.as_secs()
    )
}

const MAX_ERROR_CHARS: usize = 2000;

/// A value that must never be printed, such as an API key or a header taken from the
/// environment. `Debug` shows `<redacted>`.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

/// A request header. Values marked secret are scrubbed from error text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HeaderValue {
    Plain(String),
    Secret(Secret),
}

impl HeaderValue {
    fn as_str(&self) -> &str {
        match self {
            HeaderValue::Plain(v) => v,
            HeaderValue::Secret(s) => s.expose(),
        }
    }
}

#[derive(Clone)]
pub(crate) struct Http {
    agent: ureq::Agent,
    headers: Vec<(String, HeaderValue)>,
    /// Values scrubbed from error text on top of the secret headers, such as the bare
    /// key inside a `Bearer` header.
    secrets: Vec<Secret>,
    /// The longest a plain request may take in all. A streamed reply has no such limit:
    /// it may run as long as the model writes, and only this long a silence cuts it.
    timeout: Duration,
}

impl fmt::Debug for Http {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let names: Vec<&str> = self.headers.iter().map(|(n, _)| n.as_str()).collect();
        f.debug_struct("Http").field("headers", &names).finish()
    }
}

impl Http {
    pub(crate) fn new(timeout: Duration, headers: Vec<(String, HeaderValue)>) -> Self {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(20))
            .timeout_read(timeout)
            .timeout_write(timeout)
            .build();
        Self {
            agent,
            headers,
            secrets: Vec::new(),
            timeout,
        }
    }

    pub(crate) fn with_secret(mut self, secret: Option<&Secret>) -> Self {
        self.secrets.extend(secret.cloned());
        self
    }

    /// Replaces every secret header value in `text` and cuts it to a readable length.
    pub(crate) fn scrub(&self, text: &str) -> String {
        let mut out: String = text.chars().take(MAX_ERROR_CHARS).collect();
        let header_secrets = self.headers.iter().filter_map(|(_, value)| match value {
            HeaderValue::Secret(secret) => Some(secret),
            HeaderValue::Plain(_) => None,
        });
        for secret in header_secrets.chain(&self.secrets) {
            if !secret.expose().is_empty() {
                out = out.replace(secret.expose(), "<redacted>");
            }
        }
        out
    }

    /// Posts `body` as JSON and returns the parsed reply. HTTP errors carry the provider's
    /// own error message when it gave one.
    pub(crate) fn post_json(&self, url: &str, body: &Value) -> Result<Value, ModelError> {
        let text = self
            .send(url, body, Some(self.timeout))?
            .into_string()
            .map_err(|e| ModelError::Transport(format!("reading the response: {e}")))?;
        serde_json::from_str(&text).map_err(|e| {
            ModelError::BadResponse(format!("response is not JSON ({e}): {}", self.scrub(&text)))
        })
    }

    /// Posts `body` and reads the reply as server sent events, passing each event's name
    /// and JSON data to `on_event` as it arrives. Data that is not JSON is skipped.
    ///
    /// The reply may go on as long as the model writes; only a silence as long as the
    /// timeout cuts it. A server that ignores `stream` and answers with one JSON reply is
    /// read anyway: that reply is returned instead of events.
    pub(crate) fn post_stream(
        &self,
        url: &str,
        body: &Value,
        on_event: &mut dyn FnMut(&str, Value) -> Result<(), ModelError>,
    ) -> Result<Option<Value>, ModelError> {
        // The stream is read on a thread of its own and its events come over a channel,
        // so waiting gives up after `timeout` with no event whatever the connection does:
        // live calls sat for ten minutes on connections whose reads never timed out. A
        // reader left behind ends when its connection does, or at its next event.
        enum Piece {
            Event(String, Value),
            End(Result<Option<Value>, ModelError>),
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let http = self.clone();
        let (url, body) = (url.to_string(), body.clone());
        std::thread::spawn(move || {
            let events = tx.clone();
            let result = http.read_stream(&url, &body, &mut |event, value| {
                events
                    .send(Piece::Event(event.to_string(), value))
                    .map_err(|_| ModelError::Transport("the call was given up".into()))
            });
            let _ = tx.send(Piece::End(result));
        });
        loop {
            match rx.recv_timeout(self.timeout) {
                Ok(Piece::Event(event, value)) => on_event(&event, value)?,
                Ok(Piece::End(result)) => return result,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    return Err(ModelError::Transport(no_reply(self.timeout)));
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(ModelError::Transport("the stream reader stopped".into()));
                }
            }
        }
    }

    /// Reads a streamed reply, passing each event on as it comes.
    fn read_stream(
        &self,
        url: &str,
        body: &Value,
        on_event: &mut dyn FnMut(&str, Value) -> Result<(), ModelError>,
    ) -> Result<Option<Value>, ModelError> {
        // Comment lines (`: OPENROUTER PROCESSING`), blank lines and bare spaces keep the
        // connection open while the request waits upstream, so the read timeout never
        // fires on them. Waiting longer than the timeout with nothing but these ends the
        // call, as a silence would: free models' calls sat on them for over ten minutes.
        let last_data = Rc::new(Cell::new(Instant::now()));
        let reader = BufReader::new(Watched {
            inner: self.send(url, body, None)?.into_reader(),
            last_data: last_data.clone(),
            limit: self.timeout,
        });
        let mut event = String::new();
        let mut data = String::new();
        // Set when the first line of the reply is plain JSON rather than an event.
        let mut plain: Option<String> = None;
        let mut started = false;
        for line in reader.lines() {
            let line = line.map_err(|e| {
                ModelError::Transport(if e.kind() == std::io::ErrorKind::TimedOut {
                    no_reply(self.timeout)
                } else {
                    self.scrub(&format!("reading the stream: {e}"))
                })
            })?;
            if let Some(text) = plain.as_mut() {
                text.push('\n');
                text.push_str(&line);
                continue;
            }
            let line = line.strip_suffix('\r').unwrap_or(&line);
            if line.starts_with(':') {
                continue;
            }
            if !line.trim().is_empty() {
                last_data.set(Instant::now());
            }
            if !started && !line.trim().is_empty() {
                started = true;
                if line.trim_start().starts_with('{') {
                    plain = Some(line.to_string());
                    continue;
                }
            }
            if line.is_empty() {
                if !data.is_empty()
                    && let Ok(value) = serde_json::from_str::<Value>(&data)
                {
                    on_event(&event, value)?;
                }
                event.clear();
                data.clear();
            } else if let Some(name) = line.strip_prefix("event:") {
                event = name.trim().to_string();
            } else if let Some(more) = line.strip_prefix("data:") {
                if !data.is_empty() {
                    data.push('\n');
                }
                data.push_str(more.strip_prefix(' ').unwrap_or(more));
            }
        }
        if !data.is_empty()
            && let Ok(value) = serde_json::from_str::<Value>(&data)
        {
            on_event(&event, value)?;
        }
        match plain {
            Some(text) => serde_json::from_str(&text).map(Some).map_err(|e| {
                ModelError::BadResponse(format!(
                    "response is not JSON ({e}): {}",
                    self.scrub(&text)
                ))
            }),
            None => Ok(None),
        }
    }

    /// Sends `body`. `overall` caps the whole exchange; without it only a silence as long
    /// as the timeout ends it.
    fn send(
        &self,
        url: &str,
        body: &Value,
        overall: Option<Duration>,
    ) -> Result<ureq::Response, ModelError> {
        let mut request = self.agent.post(url).set("Content-Type", "application/json");
        if let Some(limit) = overall {
            request = request.timeout(limit);
        }
        for (name, value) in &self.headers {
            request = request.set(name, value.as_str());
        }
        match request.send_string(&body.to_string()) {
            Ok(response) => Ok(response),
            Err(ureq::Error::Status(status, response)) => {
                let header = response
                    .header("retry-after-ms")
                    .and_then(parse_retry_after_ms)
                    .or_else(|| {
                        response
                            .header("retry-after")
                            .and_then(|v| parse_retry_after(v, SystemTime::now()))
                    });
                let text = response.into_string().unwrap_or_default();
                Err(ModelError::Http {
                    status,
                    retry_after: header.or_else(|| retry_delay_in_body(&text)),
                    body: self.scrub(&error_message(&text).unwrap_or(text)),
                })
            }
            Err(ureq::Error::Transport(transport)) => {
                Err(ModelError::Transport(self.scrub(&transport.to_string())))
            }
        }
    }
}

/// Reads a `Retry-After` value: a number of seconds, or an HTTP date such as
/// `Wed, 21 Oct 2026 07:28:00 GMT`. A date in the past means no wait.
pub(crate) fn parse_retry_after(value: &str, now: SystemTime) -> Option<Duration> {
    let value = value.trim();
    if let Ok(seconds) = value.parse::<f64>() {
        return (seconds.is_finite() && seconds >= 0.0).then(|| Duration::from_secs_f64(seconds));
    }
    let at = parse_http_date(value)?;
    let now = now.duration_since(UNIX_EPOCH).ok()?.as_secs();
    Some(Duration::from_secs(at.saturating_sub(now)))
}

/// Reads OpenAI's and Azure's `retry-after-ms` header.
fn parse_retry_after_ms(value: &str) -> Option<Duration> {
    let ms = value.trim().parse::<f64>().ok()?;
    (ms.is_finite() && ms >= 0.0).then(|| Duration::from_secs_f64(ms / 1000.0))
}

/// Parses the IMF fixdate form of an HTTP date into seconds since the Unix epoch.
fn parse_http_date(value: &str) -> Option<u64> {
    let fields: Vec<&str> = value.split_whitespace().collect();
    let [_, day, month, year, time, zone] = fields.as_slice() else {
        return None;
    };
    if !zone.eq_ignore_ascii_case("GMT") && !zone.eq_ignore_ascii_case("UTC") {
        return None;
    }
    const MONTHS: [&str; 12] = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    let month = MONTHS.iter().position(|m| m.eq_ignore_ascii_case(month))? as u32 + 1;
    let day: u32 = day.parse().ok()?;
    let year: i64 = year.parse().ok()?;
    let mut hms = time.split(':').map(|p| p.parse::<u64>().ok());
    let (h, m, s) = (hms.next()??, hms.next()??, hms.next()??);
    if !(1..=31).contains(&day) || h > 23 || m > 59 || s > 60 {
        return None;
    }
    let days = days_from_civil(year, month, day);
    u64::try_from(days)
        .ok()
        .map(|d| d * 86_400 + h * 3600 + m * 60 + s)
}

/// Days since 1970-01-01 for a date in the proleptic Gregorian calendar (Howard Hinnant's
/// `days_from_civil`).
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = i64::from(month);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Gemini puts the wait in the error body, as a `RetryInfo` detail with a `retryDelay`
/// such as `"30s"`.
fn retry_delay_in_body(body: &str) -> Option<Duration> {
    let value: Value = serde_json::from_str(body).ok()?;
    let details = value.get("error")?.get("details")?.as_array()?;
    details.iter().find_map(|d| {
        let delay = d.get("retryDelay")?.as_str()?;
        let seconds: f64 = delay.trim().strip_suffix('s')?.parse().ok()?;
        (seconds.is_finite() && seconds >= 0.0).then(|| Duration::from_secs_f64(seconds))
    })
}

/// Pulls the human readable message out of the error bodies the providers send, such as
/// `{"error": {"message": "..."}}`, `{"error": "..."}`, or `{"message": "..."}`.
pub(crate) fn error_message(body: &str) -> Option<String> {
    let value: Value = serde_json::from_str(body).ok()?;
    error_text(value.get("error").unwrap_or(&value))
}

/// The message of a provider's `error` object. OpenRouter puts the upstream provider's
/// own words in `metadata.raw` and only "Provider returned error" in `message`, so the
/// raw text is added when it says more.
pub(crate) fn error_text(error: &Value) -> Option<String> {
    if let Some(text) = error.as_str() {
        return Some(text.to_string());
    }
    let message = error.get("message").and_then(Value::as_str);
    let raw = error
        .get("metadata")
        .and_then(|m| m.get("raw"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|raw| !raw.is_empty() && Some(*raw) != message);
    match (message, raw) {
        (Some(message), Some(raw)) => Some(format!("{message}: {raw}")),
        (None, Some(raw)) => Some(raw.to_string()),
        (message, None) => message.map(str::to_string),
    }
}

/// Adds every key of `extra` to the top level of `body`, replacing what is there.
pub(crate) fn merge_extra(body: &mut Value, extra: &serde_json::Map<String, Value>) {
    if let Value::Object(map) = body {
        for (key, value) in extra {
            map.insert(key.clone(), value.clone());
        }
    }
}

/// Parses tool call arguments into a JSON object, for APIs that want an object rather than
/// the raw text. Anything that is not an object becomes an empty one.
pub(crate) fn arguments_object(raw: &str) -> Value {
    match serde_json::from_str::<Value>(raw) {
        Ok(value @ Value::Object(_)) => value,
        _ => Value::Object(serde_json::Map::new()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn secrets_do_not_show_in_debug_or_errors() {
        let http = Http::new(
            Duration::from_secs(5),
            vec![(
                "Authorization".into(),
                HeaderValue::Secret(Secret::new("Bearer sk-abc123")),
            )],
        );
        assert!(!format!("{http:?}").contains("sk-abc123"));
        assert_eq!(
            http.scrub("bad header Bearer sk-abc123 sent"),
            "bad header <redacted> sent"
        );
        assert_eq!(format!("{:?}", Secret::new("x")), "<redacted>");
    }

    #[test]
    fn error_messages_are_found_in_common_shapes() {
        assert_eq!(
            error_message(r#"{"error":{"message":"bad key","type":"auth"}}"#).as_deref(),
            Some("bad key")
        );
        assert_eq!(
            error_message(r#"{"error":"model not found"}"#).as_deref(),
            Some("model not found")
        );
        assert_eq!(
            error_message(r#"{"message":"slow down"}"#).as_deref(),
            Some("slow down")
        );
        assert_eq!(error_message("<html>gateway</html>"), None);
        assert_eq!(
            error_message(r#"{"error":{"message":"Provider returned error","code":429,"metadata":{"raw":"m:free is temporarily rate-limited upstream.","provider_name":"x"}}}"#).as_deref(),
            Some("Provider returned error: m:free is temporarily rate-limited upstream.")
        );
    }

    #[test]
    fn retry_after_reads_seconds_and_http_dates() {
        let now = UNIX_EPOCH + Duration::from_secs(1_796_657_000);
        assert_eq!(
            parse_retry_after("120", now),
            Some(Duration::from_secs(120))
        );
        assert_eq!(
            parse_retry_after(" 1.5 ", now),
            Some(Duration::from_millis(1500))
        );
        assert_eq!(parse_retry_after("-3", now), None);
        assert_eq!(parse_retry_after("soon", now), None);
        // 1796657000 is Mon, 07 Dec 2026 15:23:20 GMT.
        assert_eq!(
            parse_retry_after("Mon, 07 Dec 2026 15:23:50 GMT", now),
            Some(Duration::from_secs(30))
        );
        assert_eq!(
            parse_retry_after("Mon, 07 Dec 2026 15:00:00 GMT", now),
            Some(Duration::ZERO),
            "a date in the past means retry now"
        );
        assert_eq!(
            parse_retry_after("Mon, 07 Dec 2026 15:23:50 PST", now),
            None
        );
        assert_eq!(parse_http_date("Thu, 01 Jan 1970 00:00:00 GMT"), Some(0));
        assert_eq!(
            parse_http_date("Sun, 06 Nov 1994 08:49:37 GMT"),
            Some(784_111_777)
        );
    }

    #[test]
    fn retry_waits_come_from_ms_headers_and_gemini_bodies() {
        assert_eq!(
            parse_retry_after_ms("250"),
            Some(Duration::from_millis(250))
        );
        let body = r#"{"error":{"code":429,"details":[{"@type":"type.googleapis.com/google.rpc.RetryInfo","retryDelay":"17s"}]}}"#;
        assert_eq!(retry_delay_in_body(body), Some(Duration::from_secs(17)));
        assert_eq!(retry_delay_in_body(r#"{"error":{"message":"x"}}"#), None);
    }

    #[test]
    fn arguments_become_objects() {
        assert_eq!(arguments_object(r#"{"a":1}"#), json!({"a": 1}));
        assert_eq!(arguments_object("not json"), json!({}));
        assert_eq!(arguments_object("[1]"), json!({}));
    }

    #[test]
    fn a_stream_of_keep_alive_notes_alone_ends_at_the_timeout() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut buf = [0u8; 4096];
            while !request.ends_with(b"\r\n\r\n{}") {
                match socket.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => request.extend_from_slice(&buf[..n]),
                }
            }
            let _ = socket.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
            );
            // A note every 200ms for 3s, against a 1s timeout.
            for _ in 0..15 {
                std::thread::sleep(Duration::from_millis(200));
                if socket.write_all(b": OPENROUTER PROCESSING\n\n").is_err() {
                    return;
                }
                let _ = socket.flush();
            }
        });
        let http = Http::new(Duration::from_secs(1), Vec::new());
        let started = std::time::Instant::now();
        let error = http
            .post_stream(&format!("http://{addr}/"), &json!({}), &mut |_, _| Ok(()))
            .unwrap_err();
        assert!(
            matches!(&error, ModelError::Transport(m) if m.contains("keep-alive")),
            "{error:?}"
        );
        assert!(started.elapsed() < Duration::from_millis(2500));
    }

    #[test]
    fn a_stream_of_bare_spaces_ends_at_the_timeout() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut buf = [0u8; 4096];
            while !request.ends_with(b"\r\n\r\n{}") {
                match socket.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => request.extend_from_slice(&buf[..n]),
                }
            }
            let _ = socket.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
            );
            // A space every 200ms for 3s and never a line break, against a 1s timeout.
            for _ in 0..15 {
                std::thread::sleep(Duration::from_millis(200));
                if socket.write_all(b" ").is_err() {
                    return;
                }
                let _ = socket.flush();
            }
        });
        let http = Http::new(Duration::from_secs(1), Vec::new());
        let started = std::time::Instant::now();
        let error = http
            .post_stream(&format!("http://{addr}/"), &json!({}), &mut |_, _| Ok(()))
            .unwrap_err();
        assert!(
            matches!(&error, ModelError::Transport(m) if m.contains("blank space")),
            "{error:?}"
        );
        assert!(started.elapsed() < Duration::from_millis(2500));
    }

    #[test]
    fn a_reply_that_never_starts_ends_at_the_timeout() {
        use std::io::Read;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let _ = socket.read(&mut buf);
            // No answer at all for 4s, against a 1s timeout.
            std::thread::sleep(Duration::from_secs(4));
        });
        let http = Http::new(Duration::from_secs(1), Vec::new());
        let started = std::time::Instant::now();
        let error = http
            .post_stream(&format!("http://{addr}/"), &json!({}), &mut |_, _| Ok(()))
            .unwrap_err();
        assert!(matches!(error, ModelError::Transport(_)), "{error:?}");
        assert!(
            started.elapsed() < Duration::from_millis(2500),
            "took {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn a_stream_that_goes_silent_ends_at_the_timeout() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut buf = [0u8; 4096];
            while !request.ends_with(b"\r\n\r\n{}") {
                match socket.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => request.extend_from_slice(&buf[..n]),
                }
            }
            let _ = socket.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n",
            );
            let _ = socket.flush();
            // Then nothing for 4s, against a 1s timeout.
            std::thread::sleep(Duration::from_secs(4));
        });
        let http = Http::new(Duration::from_secs(1), Vec::new());
        let started = std::time::Instant::now();
        let result = http.post_stream(&format!("http://{addr}/"), &json!({}), &mut |_, _| Ok(()));
        assert!(result.is_err(), "{result:?}");
        assert!(
            started.elapsed() < Duration::from_millis(2500),
            "took {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn a_stream_may_outlast_the_timeout_as_long_as_it_keeps_talking() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            // Read the whole request, body `{}` included, so closing leaves nothing unread
            // (which would reset the connection instead of ending it).
            let mut request = Vec::new();
            let mut buf = [0u8; 4096];
            while !request.ends_with(b"\r\n\r\n{}") {
                match socket.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => request.extend_from_slice(&buf[..n]),
                }
            }
            let _ = socket.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
            );
            // Five pieces 300ms apart: 1.5s in all, against a 1s timeout.
            for i in 0..5 {
                std::thread::sleep(Duration::from_millis(300));
                let _ = socket.write_all(format!("data: {{\"n\":{i}}}\n\n").as_bytes());
                let _ = socket.flush();
            }
            let _ = socket.shutdown(std::net::Shutdown::Write);
        });
        let http = Http::new(Duration::from_secs(1), Vec::new());
        let mut seen = Vec::new();
        let plain = http
            .post_stream(&format!("http://{addr}/"), &json!({}), &mut |_, data| {
                seen.push(data["n"].as_u64().unwrap());
                Ok(())
            })
            .unwrap();
        assert!(plain.is_none());
        assert_eq!(seen, vec![0, 1, 2, 3, 4]);
    }
}
