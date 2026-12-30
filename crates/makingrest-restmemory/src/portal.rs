//! Web pages for administrators: who has a run right now, and its diagnostics on request.
//!
//! They can do nothing else. A password opens a session, which is only in memory and in a cookie
//! that other sites cannot make the browser send. All that the server writes into a page is fixed
//! text, numbers, UUIDs and hex, so nothing has to be escaped. A bundle is untrusted: it is in
//! the page as hex, and `portal.js` shows it as text.

use crate::artifact::unhex;
use crate::diagnostics::{
    DiagnosticsBackend, DiagnosticsError, DiagnosticsMailbox, DiagnosticsRefusal,
    DiagnosticsResponse, MAX_DIAGNOSTICS_TTL,
};
use crate::presence::{ActiveRuns, PresenceBackend, RunPresence};
use crate::server::{Request, Response, hex, read, uuid};
use ring::digest::{SHA256, digest};
use ring::rand::{SystemRandom, generate};
use std::collections::VecDeque;
use std::fmt::Write;
use std::sync::{Mutex, MutexGuard, PoisonError};
use subtle::ConstantTimeEq;
use uuid::Uuid;

const COOKIE: &str = "restmemory_portal";
/// How long a session lasts after its login, in seconds, however much it is used.
const SESSION_TTL: i64 = 8 * 60 * 60;
/// The oldest sessions end when there are more.
const MAX_SESSIONS: usize = 32;
/// The requests for diagnostics that a session remembers.
const MAX_RECENT: usize = 20;
/// Wrong passwords in [`FAILURE_WINDOW`] seconds, from everyone together because the server knows
/// no addresses. After that no password is looked at until the window is over.
const MAX_FAILURES: u32 = 10;
const FAILURE_WINDOW: i64 = 60;
/// The largest form, in bytes.
const MAX_FORM: usize = 4096;

/// Nothing from elsewhere, no script in a page, and no other site may frame it.
const POLICY: &str = "default-src 'none'; script-src 'self'; style-src 'self'; \
                      form-action 'self'; base-uri 'none'; frame-ancestors 'none'";

struct Session {
    /// The SHA-256 of what is in the cookie.
    id: [u8; 32],
    expires_at: i64,
    /// Latest first.
    recent: VecDeque<Recent>,
}

#[derive(Clone)]
struct Recent {
    request_id: Uuid,
    installation_id: Uuid,
    run_hash: [u8; 32],
}

#[derive(Default)]
struct State {
    /// Oldest first.
    sessions: VecDeque<Session>,
    failures: u32,
    failures_since: i64,
}

pub(crate) struct Portal {
    /// The SHA-256 of the password, so that comparing takes the same time for every length.
    password: [u8; 32],
    state: Mutex<State>,
}

fn sha256(bytes: &[u8]) -> [u8; 32] {
    let digest = digest(&SHA256, bytes);
    digest.as_ref().try_into().expect("SHA-256 has 32 bytes")
}

impl Portal {
    pub fn new(password: &str) -> Self {
        Self {
            password: sha256(password.as_bytes()),
            state: Mutex::default(),
        }
    }

    /// `path` is what comes after `/portal`.
    pub fn handle<B: PresenceBackend + DiagnosticsBackend>(
        &self,
        presence: &ActiveRuns<B>,
        diagnostics: &DiagnosticsMailbox<B>,
        path: &[&str],
        query: Option<&str>,
        request: &mut Request<'_>,
        now: i64,
    ) -> Response {
        let method = match path {
            [] | ["portal.css" | "portal.js"] => "GET",
            ["login" | "logout" | "diagnostics"] => "POST",
            ["diagnostics", _] => "GET",
            _ => return message(404, "There is no such page."),
        };
        if request.method != method {
            return message(405, "This page cannot be used like that.");
        }
        if query.is_some() {
            return message(400, "This page has no parameters.");
        }
        match path {
            ["portal.css"] => return asset("text/css; charset=utf-8", include_str!("portal.css")),
            ["portal.js"] => {
                return asset("text/javascript; charset=utf-8", include_str!("portal.js"));
            }
            ["login"] => return self.login(request, now),
            _ => {}
        }
        let id = session_id(request.cookie);
        let recent = id.and_then(|id| self.state(now).session(&id).map(|s| s.recent.clone()));
        let (Some(id), Some(recent)) = (id, recent) else {
            return match path {
                [] => login_page(200, ""),
                _ => login_page(401, "Log in first."),
            };
        };
        match path {
            [] => match presence.active(now) {
                Ok(runs) => overview(&runs, &recent, now),
                Err(error) => failed(error.into()),
            },
            ["logout"] => {
                self.state(now).end(&id);
                let mut response = redirect("/portal".into());
                response.headers.push(("Set-Cookie", cookie("", 0)));
                response
            }
            ["diagnostics", request_id] => match uuid(request_id) {
                Some(request_id) => bundle_page(diagnostics.fetch(request_id, now), now),
                None => message(400, "This is not a request id."),
            },
            _ => {
                let form = match form(request) {
                    Ok(form) => form,
                    Err(response) => return response,
                };
                let installation_id = field(&form, "installation_id").and_then(uuid);
                let run_hash = field(&form, "run_hash").and_then(unhex);
                let (Some(installation_id), Some(run_hash)) = (installation_id, run_hash) else {
                    return message(400, "This is not a run.");
                };
                let ttl = MAX_DIAGNOSTICS_TTL;
                match diagnostics.create(installation_id, Some(run_hash), ttl, now) {
                    Ok(created) => {
                        let request_id = created.request_id;
                        // It may have ended by now, and then there is nothing to remember.
                        if let Some(session) = self.state(now).session(&id) {
                            session.recent.push_front(Recent {
                                request_id,
                                installation_id,
                                run_hash,
                            });
                            session.recent.truncate(MAX_RECENT);
                        }
                        redirect(format!("/portal/diagnostics/{request_id}"))
                    }
                    Err(DiagnosticsError::Refused(DiagnosticsRefusal::InstallationNotFound)) => {
                        message(404, "There is no such installation, or it was revoked.")
                    }
                    Err(error) => failed(error.into()),
                }
            }
        }
    }

    fn login(&self, request: &mut Request<'_>, now: i64) -> Response {
        let form = match form(request) {
            Ok(form) => form,
            Err(response) => return response,
        };
        let password = sha256(field(&form, "password").unwrap_or_default().as_bytes());
        let mut state = self.state(now);
        if state.failures >= MAX_FAILURES {
            return login_page(429, "Too many wrong passwords. Try again in a minute.");
        }
        if !bool::from(password.ct_eq(&self.password)) {
            if state.failures == 0 {
                state.failures_since = now;
            }
            state.failures += 1;
            return login_page(401, "Wrong password.");
        }
        let Ok(secret) = generate::<[u8; 32]>(&SystemRandom::new()) else {
            eprintln!("request failed: no secure random bytes");
            return message(500, "The server failed.");
        };
        let secret = hex(&secret.expose());
        state.sessions.push_back(Session {
            id: sha256(secret.as_bytes()),
            expires_at: now.saturating_add(SESSION_TTL),
            recent: VecDeque::new(),
        });
        if state.sessions.len() > MAX_SESSIONS {
            state.sessions.pop_front();
        }
        let mut response = redirect("/portal".into());
        let cookie = cookie(&secret, SESSION_TTL);
        response.headers.push(("Set-Cookie", cookie));
        response
    }

    /// The state without what is over at `now`.
    fn state(&self, now: i64) -> MutexGuard<'_, State> {
        // No change of it can be left half done by a panic.
        let state = self.state.lock();
        let mut state = state.unwrap_or_else(PoisonError::into_inner);
        state.sessions.retain(|session| now < session.expires_at);
        if now.abs_diff(state.failures_since) >= FAILURE_WINDOW as u64 {
            state.failures = 0;
        }
        state
    }
}

impl State {
    fn session(&mut self, id: &[u8; 32]) -> Option<&mut Session> {
        let mut sessions = self.sessions.iter_mut();
        sessions.find(|session| session.id.ct_eq(id).into())
    }

    fn end(&mut self, id: &[u8; 32]) {
        self.sessions
            .retain(|session| !bool::from(session.id.ct_eq(id)));
    }
}

/// Without `Secure`, because this listener has no TLS: Tailscale encrypts the connection.
fn cookie(value: &str, max_age: i64) -> String {
    format!("{COOKIE}={value}; Path=/portal; Max-Age={max_age}; HttpOnly; SameSite=Strict")
}

fn session_id(cookie: Option<&str>) -> Option<[u8; 32]> {
    let mut pairs = cookie?.split(';').filter_map(|pair| pair.split_once('='));
    let (_, secret) = pairs.find(|(name, _)| name.trim() == COOKIE)?;
    Some(sha256(secret.trim().as_bytes()))
}

fn form(request: &mut Request<'_>) -> Result<Vec<(String, String)>, Response> {
    let content_type = request.content_type.unwrap_or_default();
    let media_type = content_type.split(';').next().unwrap_or_default();
    if !(media_type.trim()).eq_ignore_ascii_case("application/x-www-form-urlencoded") {
        return Err(message(415, "This is not a form."));
    }
    let body = read(request, MAX_FORM).map_err(|response| match response.status {
        413 => message(413, "The form is too large."),
        status => message(status, "The form could not be read."),
    })?;
    let pairs = body.split(|byte| *byte == b'&');
    let pairs = pairs.map(|pair| {
        let mut parts = pair.splitn(2, |byte| *byte == b'=');
        let mut part = || decoded(parts.next().unwrap_or_default());
        Some((part()?, part()?))
    });
    let pairs: Option<_> = pairs.collect();
    pairs.ok_or_else(|| message(400, "The form is not valid."))
}

/// The text of a name or a value in a form.
fn decoded(text: &[u8]) -> Option<String> {
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text.iter();
    while let Some(byte) = rest.next() {
        bytes.push(match byte {
            b'+' => b' ',
            b'%' => {
                let mut digit = || char::from(*rest.next()?).to_digit(16);
                (digit()? * 16 + digit()?) as u8
            }
            byte => *byte,
        });
    }
    String::from_utf8(bytes).ok()
}

fn field<'a>(form: &'a [(String, String)], name: &str) -> Option<&'a str> {
    let found = form.iter().find(|(found, _)| found == name);
    found.map(|(_, value)| value.as_str())
}

fn response(status: u16, content_type: &'static str, body: String) -> Response {
    Response {
        status,
        content_type,
        headers: vec![
            ("Content-Security-Policy", POLICY.into()),
            ("Referrer-Policy", "no-referrer".into()),
        ],
        body,
    }
}

fn asset(content_type: &'static str, text: &str) -> Response {
    response(200, content_type, text.into())
}

fn redirect(to: String) -> Response {
    let mut response = response(303, "text/plain; charset=utf-8", String::new());
    response.headers.push(("Location", to));
    response
}

/// A page that loads itself again after `refresh` seconds, if there are any.
fn page(status: u16, refresh: Option<u32>, content: &str) -> Response {
    let refresh = refresh.map_or_else(String::new, |seconds| {
        format!("<meta http-equiv=\"refresh\" content=\"{seconds}\">\n")
    });
    let body = format!(
        "<!doctype html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n\
         <meta name=\"viewport\" content=\"width=device-width\">\n{refresh}\
         <title>RestMemory</title>\n<link rel=\"stylesheet\" href=\"/portal/portal.css\">\n\
         </head>\n<body>\n{content}</body>\n</html>\n"
    );
    response(status, "text/html; charset=utf-8", body)
}

fn message(status: u16, text: &str) -> Response {
    let content = format!("<p>{text}</p>\n<p><a href=\"/portal\">Active runs</a></p>\n");
    page(status, None, &content)
}

/// For what the API would answer with this. What went wrong was logged when it was made.
fn failed(answer: Response) -> Response {
    match answer.status {
        503 => message(503, "The storage cannot be used now."),
        _ => message(500, "The server failed."),
    }
}

fn login_page(status: u16, problem: &str) -> Response {
    let content = format!(
        "<h1>RestMemory</h1>\n<p role=\"alert\">{problem}</p>\n\
         <form method=\"post\" action=\"/portal/login\">\n\
         <label>Password <input type=\"password\" name=\"password\" \
         autocomplete=\"current-password\" required autofocus></label>\n\
         <button>Log in</button>\n</form>\n"
    );
    page(status, None, &content)
}

fn overview(runs: &[RunPresence], recent: &VecDeque<Recent>, now: i64) -> Response {
    let mut content = String::from(
        "<header>\n<h1>Active runs</h1>\n<form method=\"post\" action=\"/portal/logout\">\
         <button>Log out</button></form>\n</header>\n",
    );
    if runs.is_empty() {
        content += "<p>No run is active.</p>\n";
    } else {
        content +=
            "<table>\n<tr><th>Installation</th><th>Run</th><th>Last seen</th><th></th></tr>\n";
        for run in runs {
            let (id, hash) = (run.installation_id, hex(&run.run_hash));
            let ago = now.saturating_sub(run.last_seen).max(0);
            let _ = writeln!(
                content,
                "<tr><td><code>{id}</code></td><td><code>{hash}</code></td><td>{ago} s ago</td>\
                 <td><form method=\"post\" action=\"/portal/diagnostics\">\
                 <input type=\"hidden\" name=\"installation_id\" value=\"{id}\">\
                 <input type=\"hidden\" name=\"run_hash\" value=\"{hash}\">\
                 <button>Request diagnostics</button></form></td></tr>"
            );
        }
        content += "</table>\n";
    }
    if !recent.is_empty() {
        content += "<h2>Requested in this session</h2>\n<ul>\n";
        for recent in recent {
            let (request, id) = (recent.request_id, recent.installation_id);
            let hash = hex(&recent.run_hash);
            let _ = writeln!(
                content,
                "<li><a href=\"/portal/diagnostics/{request}\">Diagnostics</a> of run \
                 <code>{hash}</code> of <code>{id}</code></li>"
            );
        }
        content += "</ul>\n";
    }
    page(200, Some(10), &content)
}

fn bundle_page(fetched: Result<DiagnosticsResponse, DiagnosticsError>, now: i64) -> Response {
    let found = match fetched {
        Ok(found) => found,
        Err(DiagnosticsError::Refused(DiagnosticsRefusal::ResponseNotFound)) => {
            let content = "<h1>Diagnostics</h1>\n<p>Pending: the run has not answered yet. This \
                           page looks again every 5 seconds.</p>\n\
                           <p><a href=\"/portal\">Active runs</a></p>\n";
            return page(200, Some(5), content);
        }
        Err(DiagnosticsError::Refused(DiagnosticsRefusal::Expired)) => {
            return message(410, "The run did not answer in time.");
        }
        Err(DiagnosticsError::Refused(_)) => {
            return message(404, "There is no such request, or it was deleted.");
        }
        Err(error) => return failed(error.into()),
    };
    let id = found.request.installation_id;
    let run = found.request.run_hash.map_or("any".into(), |run| hex(&run));
    let ago = now.saturating_sub(found.responded_at).max(0);
    let (size, sha256) = (found.bundle.bytes().len(), hex(found.bundle.sha256()));
    let bundle = hex(found.bundle.bytes());
    let content = format!(
        "<h1>Diagnostics</h1>\n<p><a href=\"/portal\">Active runs</a></p>\n\
         <p>Installation <code>{id}</code><br>Run <code>{run}</code><br>\
         Received {ago} s ago, {size} bytes, SHA-256 <code>{sha256}</code></p>\n\
         <p>What follows comes from the installation and is not verified.</p>\n\
         <p id=\"note\" role=\"status\">Unpacking needs JavaScript.</p>\n\
         <pre id=\"bundle\" data-hex=\"{bundle}\"></pre>\n\
         <script src=\"/portal/portal.js\"></script>\n"
    );
    page(200, None, &content)
}
