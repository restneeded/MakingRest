//! The web pages for administrators, over real sockets. What depends on the time is asked of the
//! service itself.

use makingrest_restmemory::server::{Listener, Request, Response, Service, serve};
use makingrest_restmemory::*;
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const NOW: i64 = 1_800_000_000;
/// It has characters that a form has to encode.
const PASSWORD: &str = "correct horse+battery&staple=%\u{e9}";
const PASSWORD_FORM: &str = "password=correct+horse%2Bbattery%26staple%3D%25%c3%A9";
const FORM: &str = "application/x-www-form-urlencoded";
const JSON: &str = "application/json";
const RUN: &str = "0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f";
const NOBODY: &str = "00000000-0000-4000-8000-000000000000";
const ALL: [(&str, &str); 8] = [
    ("GET", "/portal"),
    ("GET", "/portal/portal.css"),
    ("GET", "/portal/portal.js"),
    ("POST", "/portal/login"),
    ("POST", "/portal/logout"),
    ("POST", "/portal/diagnostics"),
    (
        "GET",
        "/portal/diagnostics/00000000-0000-4000-8000-000000000000",
    ),
    ("GET", "/portal/unknown"),
];

fn service() -> Service<MemoryBackend> {
    let limits = Limits {
        per_minute: 1000,
        per_day: 1000,
    };
    let key = TokenHashKey::from_bytes(&[9; 32]);
    let signer = SnapshotSigner::from_seed(&[7; 32]);
    Service::new(MemoryBackend::default().into(), limits, key, signer, 81_920)
}

struct Reply {
    status: u16,
    head: String,
    body: String,
}

impl Reply {
    fn header(&self, name: &str) -> Option<&str> {
        let mut lines = self.head.lines().filter_map(|line| line.split_once(": "));
        let found = lines.find(|(found, _)| found.eq_ignore_ascii_case(name));
        found.map(|(_, value)| value)
    }

    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap()
    }
}

fn http(
    address: SocketAddr,
    method: &str,
    target: &str,
    content_type: &str,
    cookie: &str,
    body: &str,
) -> Reply {
    let mut stream = TcpStream::connect(address).unwrap();
    let timeout = Some(Duration::from_secs(20));
    stream.set_read_timeout(timeout).unwrap();
    let length = body.len();
    write!(
        stream,
        "{method} {target} HTTP/1.1\r\nHost: x\r\nConnection: close\r\nCookie: {cookie}\r\n\
         Content-Type: {content_type}\r\nContent-Length: {length}\r\n\r\n{body}"
    )
    .unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    let (head, body) = response.split_once("\r\n\r\n").unwrap();
    let mut reply = Reply {
        status: head[9..12].parse().unwrap(),
        head: head.into(),
        body: body.into(),
    };
    if reply.header("Transfer-Encoding") == Some("chunked") {
        let (mut rest, mut whole) = (body, String::new());
        while let Some((size, chunks)) = rest.split_once("\r\n") {
            let (chunk, after) = chunks.split_at(usize::from_str_radix(size, 16).unwrap());
            whole += chunk;
            rest = after.strip_prefix("\r\n").unwrap();
        }
        reply.body = whole;
    }
    reply
}

/// Both listeners of a service.
struct Site {
    public: SocketAddr,
    admin: SocketAddr,
}

impl Site {
    fn new(service: Service<MemoryBackend>) -> Self {
        let listen = || tiny_http::Server::http("127.0.0.1:0").unwrap();
        let (public, admin) = (listen(), listen());
        let address = |server: &tiny_http::Server| server.server_addr().to_ip().unwrap();
        let site = Self {
            public: address(&public),
            admin: address(&admin),
        };
        std::thread::spawn(|| serve(service, public, admin));
        site
    }

    fn get(&self, target: &str, cookie: &str) -> Reply {
        http(self.admin, "GET", target, "", cookie, "")
    }

    fn post(&self, target: &str, cookie: &str, form: &str) -> Reply {
        http(self.admin, "POST", target, FORM, cookie, form)
    }

    /// The cookie of a new session.
    fn login(&self) -> String {
        let reply = self.post("/portal/login", "", PASSWORD_FORM);
        assert_eq!(reply.status, 303, "{}", reply.body);
        assert_eq!(reply.header("Location"), Some("/portal"));
        let cookie = reply.header("Set-Cookie").unwrap();
        cookie.split(';').next().unwrap().into()
    }

    fn public(&self, target: &str, body: &Value) -> Reply {
        http(self.public, "POST", target, JSON, "", &body.to_string())
    }

    /// An installation with an active run.
    fn running(&self) -> Value {
        let one = self.public("/v1/installations", &json!({})).json();
        let presence = signed(&one, json!({ "run_hash": RUN, "active": true }));
        assert_eq!(self.public("/v1/presence", &presence).status, 200);
        one
    }
}

/// `fields` with the credentials of an installation and a nonce that no other has.
fn signed(enrolment: &Value, mut fields: Value) -> Value {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let since = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    fields["installation_id"] = enrolment["installation_id"].clone();
    fields["installation_token"] = enrolment["installation_token"].clone();
    fields["nonce"] = format!("{:032x}", NEXT.fetch_add(1, Ordering::Relaxed)).into();
    fields["timestamp"] = since.as_secs().into();
    fields
}

#[test]
fn without_a_password_there_is_no_portal() {
    let site = Site::new(service());
    for (method, target) in ALL {
        for address in [site.public, site.admin] {
            let reply = http(address, method, target, FORM, "", PASSWORD_FORM);
            assert_eq!(
                (reply.status, &reply.json()["error"]),
                (404, &json!("not_found"))
            );
        }
    }
}

#[test]
fn the_portal_and_its_sessions_are_for_the_portal_only() {
    let site = Site::new(service().with_portal(PASSWORD));
    let one = site.running();
    let cookie = site.login();
    for (method, target) in ALL {
        let reply = http(site.public, method, target, FORM, &cookie, PASSWORD_FORM);
        assert_eq!(
            (reply.status, &reply.json()["error"]),
            (404, &json!("not_found"))
        );
        assert_eq!(reply.header("Set-Cookie"), None);
    }
    // A session does not stand in for the credentials of an installation.
    let id = json!({ "installation_id": one["installation_id"] }).to_string();
    let reply = http(
        site.public,
        "POST",
        "/v1/diagnostics/list",
        JSON,
        &cookie,
        &id,
    );
    assert_eq!(reply.status, 401);
    // The API of administrators stays as it was: no login, and only JSON.
    let reply = site.get("/v1/admin/presence", "");
    assert_eq!(
        (reply.status, &reply.json()["runs"][0]["run_hash"]),
        (200, &json!(RUN))
    );
    assert_eq!(reply.header("Content-Type"), Some("application/json"));
    let reply = site.post("/v1/admin/diagnostics", &cookie, &id);
    assert_eq!(reply.status, 415);
}

#[test]
fn only_the_password_opens_a_session() {
    let site = Site::new(service().with_portal(PASSWORD));
    let login = site.get("/portal", "");
    assert_eq!(login.status, 200);
    assert!(login.body.contains("action=\"/portal/login\""));
    assert!(login.body.contains("name=\"password\""));
    for bad in ["", "password=", "password=PRIVATE", "x=1", "password=%zz"] {
        let reply = site.post("/portal/login", "", bad);
        assert!(matches!(reply.status, 400 | 401), "{bad}: {}", reply.status);
        assert_eq!(reply.header("Set-Cookie"), None);
        assert!(!reply.body.contains("PRIVATE"));
    }
    let reply = http(site.admin, "POST", "/portal/login", JSON, "", PASSWORD_FORM);
    assert_eq!(reply.status, 415);
    let large = format!("{PASSWORD_FORM}&x={}", "x".repeat(5000));
    assert_eq!(site.post("/portal/login", "", &large).status, 413);
    let in_url = format!("/portal/login?{PASSWORD_FORM}");
    assert_eq!(site.post(&in_url, "", "").status, 400);

    let reply = site.post("/portal/login", "", PASSWORD_FORM);
    let cookie = reply.header("Set-Cookie").unwrap();
    let (pair, attributes) = cookie.split_once("; ").unwrap();
    assert_eq!(
        attributes,
        "Path=/portal; Max-Age=28800; HttpOnly; SameSite=Strict"
    );
    assert_eq!(pair.split_once('=').unwrap().1.len(), 64);
    assert_ne!(site.login(), pair);
    assert!(site.get("/portal", pair).body.contains("Active runs"));
}

#[test]
fn every_page_needs_a_session_until_logout() {
    let site = Site::new(service().with_portal(PASSWORD));
    let one = site.running();
    let id = one["installation_id"].as_str().unwrap();
    let form = format!("installation_id={id}&run_hash={RUN}");
    let page = format!("/portal/diagnostics/{NOBODY}");
    let assert_closed = |cookie: &str| {
        let reply = site.get("/portal", cookie);
        assert!(reply.body.contains("/portal/login") && !reply.body.contains(id));
        assert_eq!(site.get(&page, cookie).status, 401);
        assert_eq!(site.post("/portal/diagnostics", cookie, &form).status, 401);
        assert_eq!(site.post("/portal/logout", cookie, "").status, 401);
    };
    let forged = format!("restmemory_portal={}", "0".repeat(64));
    for cookie in ["", "restmemory_portal=", &forged] {
        assert_closed(cookie);
    }
    let (cookie, other) = (site.login(), site.login());
    // Among other cookies as well.
    let among = format!("a=b; {cookie}; c=d");
    assert!(site.get("/portal", &among).body.contains(id));
    assert_eq!(site.get(&page, &cookie).status, 404);
    assert_eq!(site.get("/portal/logout", &cookie).status, 405);

    let reply = site.post("/portal/logout", &cookie, "");
    assert_eq!(
        (reply.status, reply.header("Location")),
        (303, Some("/portal"))
    );
    assert!(
        reply
            .header("Set-Cookie")
            .unwrap()
            .contains("=; Path=/portal; Max-Age=0;")
    );
    assert_closed(&cookie);
    assert!(site.get("/portal", &other).body.contains(id));
    // Nothing of what was refused made a request.
    let list = json!({ "installation_id": id, "installation_token": one["installation_token"] });
    let reply = site.public("/v1/diagnostics/list", &list);
    assert_eq!(reply.json(), json!({ "requests": [] }));
}

/// `{"event":"start"}` and an event with HTML in it, on a line each.
const BUNDLE: &str = "1f8b080000000000020aab564a2d4bcd2b51b2522a2e492c2a51aae5aa868be4e597a42ae92895a456807836fa0545a97636c5c945990525768939a945251a869a36fa5001a04e006a4ecb974c000000";

#[test]
fn diagnostics_are_requested_and_shown() {
    let site = Site::new(service().with_portal(PASSWORD));
    let one = site.running();
    let id = one["installation_id"].as_str().unwrap();
    let (cookie, other) = (site.login(), site.login());
    let overview = site.get("/portal", &cookie);
    assert_eq!(
        overview.header("Content-Type"),
        Some("text/html; charset=utf-8")
    );
    assert_eq!(overview.header("Cache-Control"), Some("no-store"));
    let policy = overview.header("Content-Security-Policy").unwrap();
    assert!(policy.contains("default-src 'none'") && !policy.contains("unsafe"));
    assert!(
        overview
            .body
            .contains("http-equiv=\"refresh\" content=\"10\"")
    );
    assert_eq!(overview.body.matches("Request diagnostics").count(), 1);
    for (name, value) in [("installation_id", id), ("run_hash", RUN)] {
        let input = format!("name=\"{name}\" value=\"{value}\"");
        assert!(overview.body.contains(&input), "{}", overview.body);
    }

    for (form, status) in [
        (String::new(), 400),
        (format!("installation_id={id}"), 400),
        (format!("installation_id={id}&run_hash=PRIVATE"), 400),
        (format!("installation_id={NOBODY}&run_hash={RUN}"), 404),
    ] {
        let reply = site.post("/portal/diagnostics", &cookie, &form);
        assert_eq!(reply.status, status, "{form}");
        assert!(!reply.body.contains("PRIVATE"));
    }
    let form = format!("installation_id={id}&run_hash={RUN}");
    let reply = site.post("/portal/diagnostics", &cookie, &form);
    assert_eq!(reply.status, 303, "{}", reply.body);
    let page = reply.header("Location").unwrap();
    let link = format!("href=\"{page}\"");
    assert!(site.get("/portal", &cookie).body.contains(&link));
    assert!(!site.get("/portal", &other).body.contains(&link));
    let pending = site.get(page, &cookie);
    assert_eq!(pending.status, 200);
    assert!(pending.body.contains("Pending") && pending.body.contains("http-equiv=\"refresh\""));

    // The installation gets the usual request, for this run and as long as possible.
    let list = json!({ "installation_id": id, "installation_token": one["installation_token"] });
    let requests = site.public("/v1/diagnostics/list", &list).json();
    let request = &requests["requests"][0];
    assert_eq!(requests["requests"].as_array().unwrap().len(), 1);
    assert!(page.ends_with(request["request_id"].as_str().unwrap()));
    assert_eq!(request["run_hash"], json!(RUN));
    let [created, expires] = ["created_at", "expires_at"].map(|at| request[at].as_i64().unwrap());
    assert_eq!(expires - created, 900);

    let bytes: Vec<u8> = (0..BUNDLE.len() / 2)
        .map(|at| u8::from_str_radix(&BUNDLE[2 * at..][..2], 16).unwrap())
        .collect();
    let digest = ring::digest::digest(&ring::digest::SHA256, &bytes);
    let sha256: String = digest.as_ref().iter().map(|b| format!("{b:02x}")).collect();
    let answer = json!({
        "request_id": request["request_id"],
        "bundle_hex": BUNDLE,
        "bundle_sha256": sha256,
    });
    let reply = site.public("/v1/diagnostics/respond", &signed(&one, answer));
    assert_eq!(reply.status, 201, "{}", reply.body);

    let shown = site.get(page, &cookie);
    assert_eq!(shown.status, 200);
    assert!(shown.body.contains(&format!("data-hex=\"{BUNDLE}\"")));
    assert!(shown.body.contains(&sha256) && !shown.body.contains("http-equiv=\"refresh\""));
    // The only script is the one of the server.
    assert_eq!(shown.body.matches("<script").count(), 1);
    assert!(
        shown
            .body
            .contains("<script src=\"/portal/portal.js\"></script>")
    );
    let script = site.get("/portal/portal.js", "");
    assert_eq!(
        script.header("Content-Type"),
        Some("text/javascript; charset=utf-8")
    );
    assert!(script.body.contains("DecompressionStream(\"gzip\")"));
    assert!(script.body.contains("textContent") && !script.body.contains("innerHTML"));
    let style = site.get("/portal/portal.css", "");
    assert_eq!(
        style.header("Content-Type"),
        Some("text/css; charset=utf-8")
    );
}

/// Asks the listener for administrators at a time.
fn at(
    service: &Service<MemoryBackend>,
    now: i64,
    method: &str,
    target: &str,
    cookie: Option<&str>,
    mut body: &[u8],
) -> Response {
    let request = Request {
        method,
        target,
        content_type: Some(FORM),
        cookie,
        content_length: Some(body.len()),
        body: &mut body,
    };
    service.handle(Listener::Admin, request, now)
}

fn cookie_of(response: &Response) -> Option<&str> {
    let mut headers = response.headers.iter();
    let (_, cookie) = headers.find(|(name, _)| *name == "Set-Cookie")?;
    cookie.split(';').next()
}

#[test]
fn a_session_ends_after_eight_hours_of_use() {
    let service = service().with_portal(PASSWORD);
    let login = at(
        &service,
        NOW,
        "POST",
        "/portal/login",
        None,
        PASSWORD_FORM.as_bytes(),
    );
    let cookie = cookie_of(&login);
    assert!(cookie.is_some());
    let open = |now| {
        let page = at(&service, now, "GET", "/portal", cookie, b"");
        page.body.contains("Active runs")
    };
    let end = NOW + 8 * 60 * 60;
    assert!(open(NOW) && open(end - 1));
    assert!(!open(end) && !open(end - 1));
}

#[test]
fn many_wrong_passwords_stop_logins_for_a_minute() {
    let service = service().with_portal(PASSWORD);
    let login = |now, form: &str| {
        at(
            &service,
            now,
            "POST",
            "/portal/login",
            None,
            form.as_bytes(),
        )
        .status
    };
    for _ in 0..10 {
        assert_eq!(login(NOW, "password=x"), 401);
    }
    assert_eq!(login(NOW + 59, PASSWORD_FORM), 429);
    assert_eq!(login(NOW + 60, PASSWORD_FORM), 303);
}
