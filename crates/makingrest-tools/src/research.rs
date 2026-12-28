//! Research tools: `web_search` and `web_fetch`.
//!
//! `web_search` needs no key. It uses the best backend that is available: Tavily when a
//! key is saved, then Brave Search when a key is saved, then DuckDuckGo's HTML pages, then
//! Parallel's free search for agents, then the open APIs of Stack Overflow and Wikipedia. If
//! a backend fails, the next one is tried and the answer says so. `web_fetch` reads a page and returns its readable text, cut to a
//! length the model asks for.

use crate::failure::ToolFailure;
use crate::html::{self, attribute, decode_entities, inline_text, percent_decode};
use crate::{Tool, ToolContext, ToolResult, object_schema};
use makingrest_models::ToolSpec;
use serde_json::{Value, json};
use std::cmp::Reverse;
use std::collections::HashSet;
use std::hash::BuildHasher;
use std::io::Read;
use std::time::Duration;

const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0 Safari/537.36 MakingRest";
/// Sent to the open APIs. Wikipedia's refuses programs that call themselves a browser.
const API_USER_AGENT: &str = "web-search-tool/1.0";
/// A saved Stack Exchange response filter: only the title, link and body of a question, and
/// the body, score and accepted mark of its answers.
const STACK_FILTER: &str = "!6VClTWCtynKljFM.W(OG)XM9e";
const SEARCH_TIMEOUT: Duration = Duration::from_secs(15);
const OPEN_SEARCH_TIMEOUT: Duration = Duration::from_secs(10);
const FETCH_TIMEOUT: Duration = Duration::from_secs(25);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(8);
/// Most bytes read from one page.
const MAX_PAGE_BYTES: u64 = 4 * 1024 * 1024;
const DEFAULT_RESULTS: usize = 8;
const MAX_RESULTS: usize = 15;
const DEFAULT_FETCH_CHARS: usize = 12_000;
const MAX_FETCH_CHARS: usize = 50_000;

/// The optional search keys. Either may be missing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResearchKeys {
    pub brave: Option<String>,
    pub tavily: Option<String>,
}

/// Where each backend lives. The defaults are the real services. Tests point them at a
/// local server.
#[derive(Debug, Clone)]
pub struct Endpoints {
    pub duckduckgo_html: String,
    pub duckduckgo_lite: String,
    pub brave: String,
    pub tavily: String,
    pub parallel: String,
    pub stack_overflow: String,
    pub wikipedia: String,
}

impl Default for Endpoints {
    fn default() -> Self {
        Self {
            duckduckgo_html: "https://html.duckduckgo.com/html/".into(),
            duckduckgo_lite: "https://lite.duckduckgo.com/lite/".into(),
            brave: "https://api.search.brave.com/res/v1/web/search".into(),
            tavily: "https://api.tavily.com/search".into(),
            parallel: "https://mcp.parallel.ai/mcp".into(),
            stack_overflow: "https://api.stackexchange.com/2.3/similar".into(),
            wikipedia: "https://en.wikipedia.org/w/api.php".into(),
        }
    }
}

/// One search result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub title: String,
    pub url: String,
    pub snippet: String,
}

fn agent(timeout: Duration) -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(CONNECT_TIMEOUT)
        .timeout(timeout)
        .user_agent(USER_AGENT)
        .build()
}

const TRY_AGAIN: &str = "wait a moment, then try again";

fn describe(error: ureq::Error) -> ToolFailure {
    match error {
        ureq::Error::Status(401 | 403, _) => ToolFailure::new(
            "AccessDenied",
            "the service refused the request (401 or 403)",
            "use another source; this one needs a sign in or turns programs away",
        ),
        ureq::Error::Status(429, _) => ToolFailure::new(
            "RateLimited",
            "the service is rate limiting requests (429)",
            TRY_AGAIN,
        )
        .retryable(true),
        ureq::Error::Status(code @ (404 | 410), _) => ToolFailure::new(
            "NotFound",
            format!("the service answered {code}"),
            "check the address, or find the page with web_search",
        ),
        ureq::Error::Status(code @ 500.., _) => ToolFailure::new(
            "ServiceUnavailable",
            format!("the service answered {code}"),
            TRY_AGAIN,
        )
        .retryable(true),
        ureq::Error::Status(code, _) => ToolFailure::new(
            "RequestRejected",
            format!("the service answered {code}"),
            "check the address, or use another source",
        ),
        // ureq quotes the whole header here, and the header may hold a key.
        ureq::Error::Transport(t) if t.kind() == ureq::ErrorKind::BadHeader => ToolFailure::new(
            "RequestRejected",
            "the key has a character that cannot be sent",
            "ask the person to save the key again in Settings, Keys",
        ),
        ureq::Error::Transport(t) => {
            let message = format!("the request failed: {t}");
            match t.kind() {
                ureq::ErrorKind::InvalidUrl | ureq::ErrorKind::UnknownScheme => {
                    ToolFailure::invalid_argument(message, "give a full http or https address")
                }
                ureq::ErrorKind::TooManyRedirects => {
                    ToolFailure::new("NetworkFailed", message, "use another source")
                }
                _ => ToolFailure::new(
                    "NetworkFailed",
                    message,
                    "check the address and the network connection, then try again",
                )
                .retryable(true),
            }
        }
    }
}

fn bad_answer(error: serde_json::Error) -> ToolFailure {
    ToolFailure::new(
        "BadResponse",
        format!("bad answer: {error}"),
        "use another source",
    )
}

fn read_body(response: ureq::Response, limit: u64) -> Result<Vec<u8>, ToolFailure> {
    let mut body = Vec::new();
    response
        .into_reader()
        .take(limit)
        .read_to_end(&mut body)
        .map_err(|e| {
            ToolFailure::new(
                "NetworkFailed",
                format!("could not read the answer: {e}"),
                TRY_AGAIN,
            )
            .retryable(true)
        })?;
    Ok(body)
}

fn read_text(response: ureq::Response) -> Result<String, ToolFailure> {
    let body = read_body(response, MAX_PAGE_BYTES)?;
    Ok(String::from_utf8_lossy(&body).into_owned())
}

fn cut(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_string()
    } else {
        let cut: String = text.chars().take(max.saturating_sub(1)).collect();
        format!("{}\u{2026}", cut.trim_end())
    }
}

// ----- parsing -----

/// The address a DuckDuckGo result link points to. Result links go through a redirect
/// with the real address in the `uddg` parameter.
fn real_url(href: &str) -> Option<String> {
    let href = decode_entities(href);
    if let Some(at) = href.find("uddg=") {
        let rest = &href[at + 5..];
        let value = rest.split('&').next().unwrap_or(rest);
        let url = percent_decode(value);
        return url.starts_with("http").then_some(url);
    }
    let url = if let Some(rest) = href.strip_prefix("//") {
        format!("https://{rest}")
    } else {
        href
    };
    (url.starts_with("http") && !url.contains("duckduckgo.com/y.js")).then_some(url)
}

/// Reads results out of a DuckDuckGo page. `link_class` marks the title links and
/// `snippet_class` the text under them. The HTML page and the lite page use different
/// names.
pub fn parse_duckduckgo(page: &str, link_class: &str, snippet_class: &str) -> Vec<Hit> {
    let lower = page.to_ascii_lowercase();
    let mut anchors = Vec::new();
    let mut from = 0;
    while let Some(found) = lower[from..].find(link_class) {
        let at = from + found;
        from = at + link_class.len();
        let Some(open) = lower[..at].rfind('<') else {
            continue;
        };
        if !lower[open..].starts_with("<a ") {
            continue;
        }
        let Some(gt) = lower[at..].find('>') else {
            continue;
        };
        anchors.push((open, at + gt + 1));
    }
    let mut hits = Vec::new();
    for (index, (open, body_start)) in anchors.iter().enumerate() {
        let tag = &page[*open..*body_start];
        let Some(url) = attribute(tag, "href").and_then(|h| real_url(&h)) else {
            continue;
        };
        let close = lower[*body_start..]
            .find("</a>")
            .map_or(page.len(), |n| body_start + n);
        let title = inline_text(&page[*body_start..close]);
        if title.is_empty() {
            continue;
        }
        let limit = anchors.get(index + 1).map_or(page.len(), |(next, _)| *next);
        let snippet = lower[close..limit]
            .find(snippet_class)
            .and_then(|n| {
                let at = close + n;
                let gt = lower[at..limit].find('>')? + at + 1;
                let end = ["</a>", "</td>", "</div>", "</span>"]
                    .iter()
                    .filter_map(|c| lower[gt..limit].find(c))
                    .min()
                    .map_or(limit, |n| gt + n);
                Some(inline_text(&page[gt..end]))
            })
            .unwrap_or_default();
        if hits.iter().any(|h: &Hit| h.url == url) {
            continue;
        }
        hits.push(Hit {
            title,
            url,
            snippet,
        });
    }
    hits
}

fn blocked_page(page: &str) -> bool {
    let lower = page.to_ascii_lowercase();
    lower.contains("anomaly-modal")
        || lower.contains("unusual traffic")
        || lower.contains("select all squares")
        || lower.contains("bots use duckduckgo")
}

// ----- backends -----

fn search_tavily(
    endpoint: &str,
    key: &str,
    query: &str,
    count: usize,
) -> Result<(Vec<Hit>, Option<String>), ToolFailure> {
    let body = json!({
        "query": query,
        "max_results": count,
        "search_depth": "basic",
        "include_answer": true,
    });
    let response = agent(SEARCH_TIMEOUT)
        .post(endpoint)
        .set("Authorization", &format!("Bearer {key}"))
        .set("Content-Type", "application/json")
        .send_string(&body.to_string())
        .map_err(describe)?;
    let value: Value = serde_json::from_str(&read_text(response)?).map_err(bad_answer)?;
    let hits = value["results"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    Some(Hit {
                        title: item["title"].as_str()?.trim().to_string(),
                        url: item["url"].as_str()?.to_string(),
                        snippet: cut(
                            &item["content"]
                                .as_str()
                                .unwrap_or("")
                                .split_whitespace()
                                .collect::<Vec<_>>()
                                .join(" "),
                            400,
                        ),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let answer = value["answer"]
        .as_str()
        .map(str::trim)
        .filter(|a| !a.is_empty())
        .map(str::to_string);
    Ok((hits, answer))
}

fn search_brave(
    endpoint: &str,
    key: &str,
    query: &str,
    count: usize,
) -> Result<Vec<Hit>, ToolFailure> {
    let response = agent(SEARCH_TIMEOUT)
        .get(endpoint)
        .set("X-Subscription-Token", key)
        .set("Accept", "application/json")
        .query("q", query)
        .query("count", &count.to_string())
        .call()
        .map_err(describe)?;
    let value: Value = serde_json::from_str(&read_text(response)?).map_err(bad_answer)?;
    Ok(value["web"]["results"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    Some(Hit {
                        title: inline_text(item["title"].as_str()?),
                        url: item["url"].as_str()?.to_string(),
                        snippet: cut(
                            &inline_text(item["description"].as_str().unwrap_or("")),
                            400,
                        ),
                    })
                })
                .collect()
        })
        .unwrap_or_default())
}

fn search_duckduckgo(
    html_endpoint: &str,
    lite_endpoint: &str,
    query: &str,
) -> Result<Vec<Hit>, ToolFailure> {
    let mut problems = Vec::new();
    // Set when either page did more than answer that it has nothing.
    let mut trouble = false;
    for (endpoint, link, snippet) in [
        (html_endpoint, "result__a", "result__snippet"),
        (lite_endpoint, "result-link", "result-snippet"),
    ] {
        match agent(SEARCH_TIMEOUT)
            .post(endpoint)
            .send_form(&[("q", query), ("kl", "us-en")])
            .map_err(describe)
            .and_then(|response| Ok((response.status(), read_text(response)?)))
        {
            Ok((status, page)) => {
                let hits = parse_duckduckgo(&page, link, snippet);
                if !hits.is_empty() {
                    return Ok(hits);
                }
                // The bot check comes with status 202, whatever its page says.
                let problem = if status == 202 || blocked_page(&page) {
                    trouble = true;
                    "DuckDuckGo asked for a bot check"
                } else if page.trim().is_empty() {
                    trouble = true;
                    "DuckDuckGo sent an empty page"
                } else {
                    "DuckDuckGo returned no results"
                };
                problems.push(problem.to_string());
            }
            Err(e) => {
                trouble = true;
                problems.push(e.message().to_string());
            }
        }
    }
    // Both pages usually fail the same way.
    problems.dedup();
    let problems = problems.join("; ");
    Err(if trouble {
        ToolFailure::new(
            "SearchFailed",
            problems,
            "try again in a moment, or ask the person to add a Brave or Tavily key in Settings, Keys",
        )
        .retryable(true)
    } else {
        ToolFailure::new(
            "NoResults",
            problems,
            "search for other or fewer words, or ask the person to add a Brave or Tavily key in Settings, Keys",
        )
    })
}

/// Asks Parallel's hosted MCP server, whose search is free without a key. One call is enough:
/// the server keeps no state that has to be set up first. `session` is how it counts use.
fn search_parallel(endpoint: &str, session: &str, query: &str) -> Result<Vec<Hit>, ToolFailure> {
    let body = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {
            "name": "web_search",
            "arguments": {
                "objective": query,
                "search_queries": [query],
                "session_id": session,
            },
        },
    });
    let response = agent(SEARCH_TIMEOUT)
        .post(endpoint)
        .set("User-Agent", API_USER_AGENT)
        .set("Content-Type", "application/json")
        .set("Accept", "application/json, text/event-stream")
        .send_string(&body.to_string())
        .map_err(describe)?;
    let text = read_text(response)?;
    // The answer is plain JSON, or the last message of an event stream.
    let message = text
        .lines()
        .rev()
        .find_map(|line| line.strip_prefix("data:"))
        .unwrap_or(&text);
    let value: Value = serde_json::from_str(message).map_err(bad_answer)?;
    // Its words are not quoted: they tell the reader what to do next.
    if value["error"].is_object() || value["result"]["isError"] == true {
        return Err(ToolFailure::new(
            "ServiceUnavailable",
            "the service reported an error",
            TRY_AGAIN,
        )
        .retryable(true));
    }
    let Some(items) = value["result"]["structuredContent"]["results"].as_array() else {
        return Err(no_list());
    };
    Ok(items
        .iter()
        .filter_map(|item| {
            let url = item["url"].as_str().filter(|u| u.starts_with("http"))?;
            let excerpts: Vec<&str> = item["excerpts"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .flat_map(str::split_whitespace)
                .collect();
            Some(Hit {
                title: item["title"]
                    .as_str()
                    .map(str::trim)
                    .filter(|t| !t.is_empty())
                    .unwrap_or(url)
                    .to_string(),
                url: url.to_string(),
                snippet: cut(&excerpts.join(" "), 400),
            })
        })
        .collect())
}

fn no_list() -> ToolFailure {
    ToolFailure::new(
        "BadResponse",
        "bad answer: it has no list of results",
        "use another source",
    )
}

/// Asks an open API that needs no key, and returns the list of results at `list`, a JSON
/// pointer. An answer without that list is an error, not an empty result.
fn open_api(
    endpoint: &str,
    params: &[(&str, &str)],
    list: &str,
) -> Result<Vec<Value>, ToolFailure> {
    let mut request = agent(OPEN_SEARCH_TIMEOUT)
        .get(endpoint)
        .set("User-Agent", API_USER_AGENT);
    for (name, value) in params {
        request = request.query(name, value);
    }
    let response = request.call().map_err(describe)?;
    let mut value: Value = serde_json::from_str(&read_text(response)?).map_err(bad_answer)?;
    match value.pointer_mut(list).map(Value::take) {
        Some(Value::Array(items)) => Ok(items),
        _ => Err(no_list()),
    }
}

/// Questions like the query. The snippet is the best answer when there is one, because
/// Stack Overflow's own pages turn `web_fetch` away.
fn search_stack_overflow(
    endpoint: &str,
    query: &str,
    count: usize,
) -> Result<Vec<Hit>, ToolFailure> {
    let items = open_api(
        endpoint,
        &[
            ("site", "stackoverflow"),
            ("order", "desc"),
            ("sort", "relevance"),
            ("filter", STACK_FILTER),
            ("pagesize", &count.to_string()),
            ("title", query),
        ],
        "/items",
    )?;
    let text = |post: &Value| inline_text(post["body"].as_str().unwrap_or(""));
    Ok(items
        .iter()
        .filter_map(|item| {
            let answer = item["answers"].as_array().and_then(|answers| {
                answers.iter().max_by_key(|a| {
                    (
                        a["is_accepted"].as_bool().unwrap_or(false),
                        a["score"].as_i64().unwrap_or(0),
                    )
                })
            });
            Some(Hit {
                title: inline_text(item["title"].as_str()?),
                url: item["link"].as_str()?.to_string(),
                snippet: match answer {
                    Some(answer) => cut(&format!("Answer: {}", text(answer)), 400),
                    None => cut(&text(item), 400),
                },
            })
        })
        .collect())
}

fn search_wikipedia(endpoint: &str, query: &str, count: usize) -> Result<Vec<Hit>, ToolFailure> {
    let items = open_api(
        endpoint,
        &[
            ("action", "query"),
            ("list", "search"),
            ("format", "json"),
            ("srlimit", &count.to_string()),
            ("srsearch", query),
        ],
        "/query/search",
    )?;
    Ok(items
        .iter()
        .filter_map(|item| {
            let title = item["title"].as_str()?;
            Some(Hit {
                title: title.to_string(),
                url: format!(
                    "https://en.wikipedia.org/wiki/{}",
                    html::percent_encode(&title.replace(' ', "_"))
                ),
                snippet: cut(&inline_text(item["snippet"].as_str().unwrap_or("")), 400),
            })
        })
        .collect())
}

/// The words of a text that say what it is about, in lower case and without a plural `s`.
fn topic_words(text: &str) -> HashSet<String> {
    const COMMON: [&str; 24] = [
        "a", "an", "and", "are", "at", "by", "can", "do", "does", "for", "from", "how", "in", "is",
        "it", "of", "on", "or", "the", "to", "what", "when", "who", "with",
    ];
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty() && !COMMON.contains(w))
        .map(|w| match w.strip_suffix('s') {
            Some(stem) if stem.len() > 2 => stem.to_string(),
            _ => w.to_string(),
        })
        .collect()
}

/// Asks Stack Overflow and Wikipedia. Results that share more words with the query come
/// first, with a word in the title worth more than one in the snippet, because either site
/// answers questions outside its field with something unrelated. Equal ones take turns, so
/// that neither site crowds the other out. Returns which of them had results. Problems go to `notes`.
fn search_open_sources(
    endpoints: &Endpoints,
    query: &str,
    count: usize,
    notes: &mut Vec<String>,
) -> Option<(&'static str, Vec<Hit>)> {
    let mut hits_or_note = |name: &str, found: Result<Vec<Hit>, ToolFailure>| match found {
        Ok(hits) => {
            if hits.is_empty() {
                notes.push(format!("{name} found nothing"));
            }
            hits
        }
        Err(e) => {
            notes.push(format!("{name} failed ({})", e.message()));
            Vec::new()
        }
    };
    let stack = hits_or_note(
        "Stack Overflow",
        search_stack_overflow(&endpoints.stack_overflow, query, count),
    );
    let wiki = hits_or_note(
        "Wikipedia",
        search_wikipedia(&endpoints.wikipedia, query, count),
    );
    let backend = match (stack.is_empty(), wiki.is_empty()) {
        (true, true) => return None,
        (false, true) => "Stack Overflow",
        (true, false) => "Wikipedia",
        (false, false) => "Stack Overflow and Wikipedia",
    };
    let (mut stack, mut wiki) = (stack.into_iter(), wiki.into_iter());
    let mut hits = Vec::new();
    loop {
        let before = hits.len();
        hits.extend(stack.next());
        hits.extend(wiki.next());
        if hits.len() == before {
            break;
        }
    }
    let wanted = topic_words(query);
    let shared = |text: &str| topic_words(text).intersection(&wanted).count();
    hits.sort_by_cached_key(|h| Reverse(2 * shared(&h.title) + shared(&h.snippet)));
    Some((backend, hits))
}

fn random() -> u64 {
    std::hash::RandomState::new().hash_one(0)
}

/// Searches the web, with no key needed.
pub struct WebSearch {
    keys: Box<dyn Fn() -> ResearchKeys + Send + Sync>,
    endpoints: Endpoints,
    /// Random, and new for every tool, so it says nothing about the person.
    session: String,
}

impl WebSearch {
    /// Searches with the same keys every time.
    pub fn new(keys: ResearchKeys) -> Self {
        Self::with_endpoints(keys, Endpoints::default())
    }

    pub fn with_endpoints(keys: ResearchKeys, endpoints: Endpoints) -> Self {
        Self::with_resolver(move || keys.clone(), endpoints)
    }

    /// Asks `keys` for the current keys once at the start of every search, so a key that
    /// is added, replaced or removed counts from the next search on.
    pub fn with_resolver(
        keys: impl Fn() -> ResearchKeys + Send + Sync + 'static,
        endpoints: Endpoints,
    ) -> Self {
        Self {
            keys: Box::new(keys),
            endpoints,
            session: format!("{:016x}{:016x}", random(), random()),
        }
    }

    fn search(&self, query: &str, count: usize) -> Result<String, ToolFailure> {
        let keys = (self.keys)();
        let mut notes: Vec<String> = Vec::new();
        let mut found: Option<(&str, Vec<Hit>, Option<String>)> = None;
        if let Some(key) = &keys.tavily {
            match search_tavily(&self.endpoints.tavily, key, query, count) {
                Ok((hits, answer)) if !hits.is_empty() => found = Some(("Tavily", hits, answer)),
                Ok(_) => notes.push("Tavily found nothing".into()),
                Err(e) => notes.push(format!("Tavily failed ({})", e.message())),
            }
        }
        if found.is_none()
            && let Some(key) = &keys.brave
        {
            match search_brave(&self.endpoints.brave, key, query, count) {
                Ok(hits) if !hits.is_empty() => found = Some(("Brave Search", hits, None)),
                Ok(_) => notes.push("Brave Search found nothing".into()),
                Err(e) => notes.push(format!("Brave Search failed ({})", e.message())),
            }
        }
        let (backend, mut hits, answer) = match found {
            Some(found) => found,
            None => match search_duckduckgo(
                &self.endpoints.duckduckgo_html,
                &self.endpoints.duckduckgo_lite,
                query,
            ) {
                Ok(hits) => ("DuckDuckGo", hits, None),
                Err(e) => {
                    notes.push(format!("DuckDuckGo failed ({})", e.message()));
                    let general = search_parallel(&self.endpoints.parallel, &self.session, query);
                    let found = match general {
                        Ok(hits) if !hits.is_empty() => Some(("Parallel", hits)),
                        other => {
                            notes.push(match other {
                                Ok(_) => "Parallel found nothing".into(),
                                Err(e) => format!("Parallel failed ({})", e.message()),
                            });
                            search_open_sources(&self.endpoints, query, count, &mut notes)
                        }
                    };
                    match found {
                        Some((backend, hits)) => (backend, hits, None),
                        None => {
                            let message = format!("web search failed: {}", notes.join("; "));
                            return Err(e.with_message(message));
                        }
                    }
                }
            },
        };
        hits.truncate(count);
        let mut text = format!("Results for \"{query}\" from {backend}:\n");
        if !notes.is_empty() {
            text.push_str(&format!("(Note: {}.)\n", notes.join("; ")));
        }
        if let Some(answer) = answer {
            text.push_str(&format!("\nSummary: {}\n", cut(&answer, 800)));
        }
        for (i, hit) in hits.iter().enumerate() {
            text.push_str(&format!("\n{}. {}\n   {}\n", i + 1, hit.title, hit.url));
            if !hit.snippet.is_empty() {
                text.push_str(&format!("   {}\n", hit.snippet));
            }
        }
        text.push_str("\nUse web_fetch on a result to read the page.");
        Ok(text)
    }
}

impl Tool for WebSearch {
    fn name(&self) -> &'static str {
        "web_search"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name().into(),
            description: "Search the web and get a ranked list of results, each with a title, a link and a short snippet. Use it to look up documentation, error messages, current facts or anything you are not sure of. Then call web_fetch on the best links to read them. Keep queries short and specific.".into(),
            parameters: object_schema(
                json!({
                    "query": { "type": "string", "description": "What to search for." },
                    "count": { "type": "integer", "description": format!("How many results, 1 to {MAX_RESULTS}. Defaults to {DEFAULT_RESULTS}.") },
                }),
                &["query"],
            ),
        }
    }

    fn call(&self, _ctx: &ToolContext, args: &Value) -> ToolResult {
        let Some(query) = args
            .get("query")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|q| !q.is_empty())
        else {
            return ToolFailure::invalid_argument(
                "web_search needs a non empty `query` string",
                "set `query` to what to search for",
            )
            .into();
        };
        let count = args
            .get("count")
            .and_then(Value::as_u64)
            .map_or(DEFAULT_RESULTS, |n| (n as usize).clamp(1, MAX_RESULTS));
        ToolResult::from_result(self.search(query, count))
    }
}

// ----- web_fetch -----

/// Reads a page and returns its readable text.
pub struct WebFetch;

fn is_text_type(content_type: &str) -> bool {
    content_type.starts_with("text/")
        || ["json", "xml", "javascript", "yaml", "toml", "markdown"]
            .iter()
            .any(|t| content_type.contains(t))
}

/// Builds the answer for a fetched body. Split out so it can be tested without a network.
fn render_page(
    url: &str,
    content_type: &str,
    body: &[u8],
    start: usize,
    max_chars: usize,
) -> Result<String, ToolFailure> {
    let content_type = content_type.to_ascii_lowercase();
    if content_type.contains("pdf") || body.starts_with(b"%PDF") {
        return Err(ToolFailure::new(
            "UnsupportedContent",
            format!(
                "{url} is a PDF ({} bytes), and PDF text is not extracted here",
                body.len()
            ),
            format!(
                "download it with the shell, for example `curl -L -o doc.pdf \"{url}\"`, and read it with a tool such as pdftotext if one is installed"
            ),
        ));
    }
    let text = String::from_utf8_lossy(body);
    let unlabeled = content_type.is_empty() || content_type.contains("octet");
    let looks_html =
        content_type.contains("html") || (unlabeled && text.trim_start().starts_with('<'));
    let (title, readable) = if looks_html {
        let page = html::extract(&text);
        (page.title, page.text)
    } else if is_text_type(&content_type) || content_type.is_empty() {
        (String::new(), text.trim().to_string())
    } else {
        return Err(ToolFailure::new(
            "UnsupportedContent",
            format!("{url} is {content_type}, which is not text"),
            "download it with the shell if you need it",
        ));
    };
    if readable.trim().is_empty() {
        return Err(ToolFailure::new(
            "NoReadableText",
            format!("{url} had no readable text; it may need JavaScript to show its content"),
            "use another source for the same information",
        ));
    }
    let total = readable.chars().count();
    if start >= total {
        return Err(ToolFailure::invalid_argument(
            format!("start {start} is past the end of the page, which has {total} characters"),
            format!("set `start` below {total}"),
        ));
    }
    let shown: String = readable.chars().skip(start).take(max_chars).collect();
    let end = start + shown.chars().count();
    let mut out = format!("URL: {url}\n");
    if !title.is_empty() {
        out.push_str(&format!("Title: {title}\n"));
    }
    if end < total {
        out.push_str(&format!(
            "Showing characters {start} to {end} of {total}. Call web_fetch again with start={end} for more.\n"
        ));
    } else if start > 0 {
        out.push_str(&format!("Showing characters {start} to {end}, the end.\n"));
    } else {
        out.push_str(&format!("{total} characters.\n"));
    }
    out.push('\n');
    out.push_str(&shown);
    Ok(out)
}

impl WebFetch {
    fn fetch(&self, url: &str, start: usize, max_chars: usize) -> Result<String, ToolFailure> {
        if !(url.starts_with("http://") || url.starts_with("https://")) {
            return Err(ToolFailure::invalid_argument(
                "web_fetch only reads http and https addresses",
                "give a full address, such as https://example.com/page; read_file reads local files",
            ));
        }
        let response = agent(FETCH_TIMEOUT)
            .get(url)
            .set(
                "Accept",
                "text/html,application/xhtml+xml,text/plain;q=0.9,*/*;q=0.5",
            )
            .call()
            .map_err(|e| {
                let failure = describe(e);
                let message = format!("could not fetch {url}: {}", failure.message());
                failure.with_message(message)
            })?;
        let content_type = response.content_type().to_string();
        let final_url = response.get_url().to_string();
        let body = read_body(response, MAX_PAGE_BYTES)?;
        render_page(&final_url, &content_type, &body, start, max_chars)
    }
}

impl Tool for WebFetch {
    fn name(&self) -> &'static str {
        "web_fetch"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name().into(),
            description: "Fetch a web page by its address and return its readable text, with scripts, menus and page furniture removed. Works for articles, documentation, issues and plain text or JSON. Long pages are cut at max_chars; page through them with `start`. PDFs and other files are not read. It can also reach local addresses such as http://localhost:3000, which helps when checking something you are building.".into(),
            parameters: object_schema(
                json!({
                    "url": { "type": "string", "description": "A full http or https address." },
                    "max_chars": { "type": "integer", "description": format!("How many characters to return, up to {MAX_FETCH_CHARS}. Defaults to {DEFAULT_FETCH_CHARS}.") },
                    "start": { "type": "integer", "description": "Character offset to start from, to read the next part of a long page. Defaults to 0." },
                }),
                &["url"],
            ),
        }
    }

    fn call(&self, _ctx: &ToolContext, args: &Value) -> ToolResult {
        let Some(url) = args
            .get("url")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|u| !u.is_empty())
        else {
            return ToolFailure::invalid_argument(
                "web_fetch needs a `url` string",
                "set `url` to a full http or https address",
            )
            .into();
        };
        let max_chars = args
            .get("max_chars")
            .and_then(Value::as_u64)
            .map_or(DEFAULT_FETCH_CHARS, |n| {
                (n as usize).clamp(500, MAX_FETCH_CHARS)
            });
        let start = args.get("start").and_then(Value::as_u64).unwrap_or(0) as usize;
        ToolResult::from_result(self.fetch(url, start, max_chars))
    }
}

/// Used by the key check in Settings: one small search against a keyed backend.
/// An error is in words for the person.
pub fn check_key(service: &str, key: &str) -> Result<(), String> {
    let endpoints = Endpoints::default();
    let words = |e: ToolFailure| e.message().to_string();
    match service {
        "tavily" => search_tavily(&endpoints.tavily, key, "test", 1)
            .map(|_| ())
            .map_err(words),
        "brave" => search_brave(&endpoints.brave, key, "test", 1)
            .map(|_| ())
            .map_err(words),
        other => Err(format!("`{other}` is not a search service")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testserver::{Server, serve};

    const DDG_PAGE: &str = r#"
<div class="result results_links">
 <h2 class="result__title"><a rel="nofollow" class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fdoc.rust-lang.org%2Fbook%2F&amp;rut=abc">The Rust <b>Programming</b> Language</a></h2>
 <a class="result__snippet" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fdoc.rust-lang.org%2Fbook%2F">An introduction &amp; guide to <b>Rust</b>.</a>
</div>
<div class="result result--ad">
 <a class="result__a" href="//duckduckgo.com/y.js?ad_provider=bing">Buy stuff</a>
</div>
<div class="result">
 <a class="result__a" href='https://example.com/two'>Second   result</a>
 <div class="result__snippet">Second snippet</div>
</div>
"#;

    #[test]
    fn duckduckgo_results_are_parsed() {
        let hits = parse_duckduckgo(DDG_PAGE, "result__a", "result__snippet");
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].title, "The Rust Programming Language");
        assert_eq!(hits[0].url, "https://doc.rust-lang.org/book/");
        assert_eq!(hits[0].snippet, "An introduction & guide to Rust.");
        assert_eq!(hits[1].url, "https://example.com/two");
        assert_eq!(hits[1].title, "Second result");
        assert_eq!(hits[1].snippet, "Second snippet");
    }

    #[test]
    fn duckduckgo_lite_results_are_parsed() {
        let page = r#"<table><tr><td>1.</td><td><a rel="nofollow" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fa.example%2Fx%3Fq%3D1%26r%3D2&amp;rut=1" class='result-link'>Lite one</a></td></tr>
<tr><td class='result-snippet'>Lite <b>snippet</b></td></tr></table>"#;
        let hits = parse_duckduckgo(page, "result-link", "result-snippet");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].url, "https://a.example/x?q=1&r=2");
        assert_eq!(hits[0].snippet, "Lite snippet");
    }

    fn local(server: &Server) -> Endpoints {
        Endpoints {
            duckduckgo_html: format!("{}/html/", server.base),
            duckduckgo_lite: format!("{}/lite/", server.base),
            brave: format!("{}/brave", server.base),
            tavily: format!("{}/tavily", server.base),
            parallel: format!("{}/parallel", server.base),
            stack_overflow: format!("{}/stack", server.base),
            wikipedia: format!("{}/wiki", server.base),
        }
    }

    fn keyless(server: &Server) -> WebSearch {
        WebSearch::with_endpoints(ResearchKeys::default(), local(server))
    }

    fn ctx() -> ToolContext {
        ToolContext::new(".")
    }

    #[test]
    fn search_without_keys_uses_duckduckgo() {
        let server = serve(vec![("/html/", 200, "text/html", DDG_PAGE.into())]);
        let result = keyless(&server).call(&ctx(), &json!({"query": "rust book", "count": 1}));
        assert!(result.ok, "{}", result.content);
        assert!(result.content.contains("from DuckDuckGo"));
        assert!(result.content.contains("1. The Rust Programming Language"));
        assert!(
            !result.content.contains("example.com/two"),
            "count is honored"
        );
        let seen = server.seen.lock().unwrap();
        assert!(seen[0].starts_with("POST /html/"));
        assert!(seen[0].contains("q=rust+book"));
    }

    #[test]
    fn search_falls_back_to_the_lite_page() {
        let lite = r#"<a class="result-link" href="https://l.example/">Lite hit</a>"#;
        let server = serve(vec![
            ("/html/", 200, "text/html", "<html>nothing</html>".into()),
            ("/lite/", 200, "text/html", lite.into()),
        ]);
        let result = keyless(&server).call(&ctx(), &json!({"query": "x"}));
        assert!(result.ok, "{}", result.content);
        assert!(result.content.contains("Lite hit"));
    }

    #[test]
    fn a_bot_check_is_reported_with_a_way_out() {
        let server = serve(vec![(
            "/",
            200,
            "text/html",
            "<div class='anomaly-modal'>select all squares</div>".into(),
        )]);
        let result = keyless(&server).call(&ctx(), &json!({"query": "x"}));
        assert!(!result.ok);
        assert!(result.content.contains("bot check"));
        assert!(result.content.contains("Brave or Tavily key"));
    }

    const CHALLENGE: &str = "<form id='challenge-form'><div class='anomaly-modal__title'>Unfortunately, bots use DuckDuckGo too.</div><a href='https://duckduckgo.com/'>DuckDuckGo</a></form>";
    const STACK: &str = r#"{"items":[
        {"title":"Is &lt;T&gt; ok?","link":"https://stackoverflow.com/questions/1/a","body":"<p>question one</p>","answers":[
            {"is_accepted":true,"score":2,"body":"<p>Use <code>gather</code> &amp; wait.</p>"},
            {"is_accepted":false,"score":90,"body":"<p>popular</p>"}]},
        {"title":"Second","link":"https://stackoverflow.com/questions/2/b","body":"<p>question two</p>"},
        {"title":"No link"}]}"#;
    const WIKI: &str = r#"{"query":{"search":[{"title":"C++ (language)","snippet":"A <span class=\"searchmatch\">general</span> &quot;purpose&quot; one"}]}}"#;
    const NO_STACK: &str = r#"{"items":[]}"#;
    const NO_WIKI: &str = r#"{"query":{"search":[]}}"#;

    #[test]
    fn a_blocked_duckduckgo_falls_back_to_the_open_sources() {
        for (what, status, page, note) in [
            ("bot check", 202, CHALLENGE, "asked for a bot check"),
            (
                "bot check with 200",
                200,
                CHALLENGE,
                "asked for a bot check",
            ),
            (
                "unknown bot check",
                202,
                "<p>new</p>",
                "asked for a bot check",
            ),
            ("refused", 403, "no", "refused the request"),
            ("limited", 429, "no", "rate limiting"),
            ("down", 503, "no", "answered 503"),
            ("empty", 200, " \n", "sent an empty page"),
            (
                "cut short",
                200,
                "<a class=\"result__a\" href=",
                "no results",
            ),
            ("no results", 200, "<html>none</html>", "no results"),
        ] {
            let server = serve(vec![
                ("/html/", status, "text/html", page.into()),
                ("/lite/", status, "text/html", page.into()),
                ("/stack", 200, "application/json", STACK.into()),
                ("/wiki", 200, "application/json", WIKI.into()),
            ]);
            let result = keyless(&server).call(&ctx(), &json!({"query": "a b"}));
            let text = &result.content;
            assert!(result.ok, "{what}: {text}");
            assert!(
                text.contains("from Stack Overflow and Wikipedia:"),
                "{text}"
            );
            assert!(text.contains("(Note: DuckDuckGo failed ("), "{text}");
            assert_eq!(text.matches(note).count(), 1, "{what}: {text}");
            // The two take turns, and nothing of DuckDuckGo's page is a result.
            for hit in [
                "\n1. Is <T> ok?\n   https://stackoverflow.com/questions/1/a\n   Answer: Use gather & wait.\n",
                "\n2. C++ (language)\n   https://en.wikipedia.org/wiki/C%2B%2B_%28language%29\n   A general \"purpose\" one\n",
                "\n3. Second\n   https://stackoverflow.com/questions/2/b\n   question two\n",
            ] {
                assert!(text.contains(hit), "{hit} is not in {text}");
            }
            assert!(!text.contains("\n4. "), "{text}");
            let seen = server.seen.lock().unwrap();
            assert_eq!(seen.len(), 5, "each source is asked once: {seen:?}");
            assert!(seen[2].starts_with("POST /parallel "), "{seen:?}");
            for request in &seen[2..] {
                let request = request.to_ascii_lowercase();
                assert!(
                    request.contains(&format!("user-agent: {API_USER_AGENT}\r\n")),
                    "{request}"
                );
                assert!(!request.contains("mozilla"), "{request}");
            }
        }
    }

    const PARALLEL: &str = r#"{"jsonrpc":"2.0","id":1,"result":{"content":[{"type":"text","text":"{}"}],"structuredContent":{"results":[
        {"url":"https://learn.example/span","title":" Span<T> docs ","excerpts":["First\n\n  part of Vec<T>.","Second."]},
        {"url":"https://news.example/today","title":null,"excerpts":[]},
        {"url":"javascript:alert(1)","title":"Not a page","excerpts":["no"]},
        {"title":"No address","excerpts":["no"]}]}}}"#;

    #[test]
    fn a_blocked_duckduckgo_falls_back_to_parallel_first() {
        let stream = format!(
            "event: message\ndata: {{\"method\":\"notifications/message\"}}\n\nevent: message\ndata: {}\n\n",
            PARALLEL.replace('\n', "")
        );
        for (kind, reply) in [
            ("application/json", PARALLEL.to_string()),
            ("text/event-stream", stream),
        ] {
            let server = serve(vec![
                ("/parallel", 200, kind, reply),
                ("/", 202, "text/html", CHALLENGE.into()),
            ]);
            let search = keyless(&server);
            let result = search.call(&ctx(), &json!({"query": "span \"docs\""}));
            let text = &result.content;
            assert!(result.ok, "{text}");
            assert!(text.contains("from Parallel:"), "{text}");
            assert!(text.contains("bot check"), "{text}");
            assert!(
                text.contains("\n1. Span<T> docs\n   https://learn.example/span\n   First part of Vec<T>. Second.\n"),
                "{text}"
            );
            assert!(
                text.contains("\n2. https://news.example/today\n   https://news.example/today\n"),
                "{text}"
            );
            assert!(!text.contains("\n3. "), "{text}");

            let one = search.call(&ctx(), &json!({"query": "span", "count": 1}));
            assert!(!one.content.contains("\n2. "), "{}", one.content);
            let seen = server.seen.lock().unwrap();
            assert_eq!(seen.len(), 6, "nothing after Parallel is asked: {seen:?}");
            let sent = |request: &str| -> Value {
                serde_json::from_str(&request[request.find('{').unwrap()..]).unwrap()
            };
            let (first, second) = (sent(&seen[2]), sent(&seen[5]));
            let arguments = &first["params"]["arguments"];
            assert_eq!(arguments["objective"], "span \"docs\"");
            assert_eq!(arguments["search_queries"], json!(["span \"docs\""]));
            let session = &arguments["session_id"];
            assert_eq!(session.as_str().unwrap().len(), 32);
            assert_eq!(session, &second["params"]["arguments"]["session_id"]);
        }
    }

    #[test]
    fn a_failing_parallel_falls_back_to_the_open_sources() {
        for (what, status, reply, note) in [
            ("limited", 429, "{}", "rate limiting"),
            ("refused", 403, "{}", "refused the request"),
            ("down", 503, "{}", "answered 503"),
            ("challenge", 200, CHALLENGE, "bad answer"),
            ("empty body", 200, "", "bad answer"),
            ("cut short", 200, "data: {\"result\":{", "bad answer"),
            ("no list", 200, r#"{"result":{}}"#, "no list of results"),
            (
                "tool error",
                200,
                r#"{"result":{"isError":true,"content":[{"type":"text","text":"SIGN UP"}]}}"#,
                "reported an error",
            ),
            (
                "protocol error",
                200,
                r#"{"error":{"code":-32000,"message":"SIGN UP"}}"#,
                "reported an error",
            ),
            (
                "no results",
                200,
                r#"{"result":{"structuredContent":{"results":[]}}}"#,
                "Parallel found nothing",
            ),
        ] {
            let server = serve(vec![
                ("/parallel", status, "application/json", reply.into()),
                ("/stack", 200, "application/json", STACK.into()),
                ("/wiki", 200, "application/json", WIKI.into()),
                ("/", 202, "text/html", CHALLENGE.into()),
            ]);
            let result = keyless(&server).call(&ctx(), &json!({"query": "x"}));
            let text = &result.content;
            assert!(result.ok, "{what}: {text}");
            assert!(
                text.contains("from Stack Overflow and Wikipedia:"),
                "{what}: {text}"
            );
            assert!(text.contains("Parallel f"), "{what}: {text}");
            assert!(text.contains(note), "{what}: {text}");
            assert!(!text.contains("SIGN UP"), "{what}: {text}");
            assert!(!text.contains("anomaly"), "{what}: {text}");
        }
    }

    #[test]
    fn open_sources_are_ordered_by_what_they_share_with_the_query() {
        let stack = r#"{"items":[
            {"title":"Regex to match the history of a string","link":"https://stackoverflow.com/questions/1/a","body":"<p>How do I match it?</p>"},
            {"title":"How to do this in the shell","link":"https://stackoverflow.com/questions/2/b","body":"<p>no</p>"}]}"#;
        let wiki = r#"{"query":{"search":[
            {"title":"Pont du Gard","snippet":"a Roman aqueduct bridge"},
            {"title":"Roman aqueduct","snippet":"The Romans built aqueducts"}]}}"#;
        let server = serve(vec![
            ("/stack", 200, "application/json", stack.into()),
            ("/wiki", 200, "application/json", wiki.into()),
            ("/", 202, "text/html", CHALLENGE.into()),
        ]);
        let search = |count: usize| {
            let args = json!({"query": "history of the Roman aqueducts", "count": count});
            keyless(&server).call(&ctx(), &args).content
        };
        let text = search(4);
        for hit in [
            "\n1. Roman aqueduct\n",
            // As good as the next one, which comes second in its own list.
            "\n2. Regex to match",
            "\n3. Pont du Gard\n",
            "\n4. How to do this",
        ] {
            assert!(text.contains(hit), "{hit} is not in {text}");
        }
        // The best one is kept even when it is not the first of its own list.
        let text = search(1);
        assert!(text.contains("\n1. Roman aqueduct\n"), "{text}");
    }

    #[test]
    fn the_lite_page_is_asked_when_reading_the_html_page_fails() {
        use std::io::{BufRead, BufReader, Write};
        // Promises more than it sends, so reading the body fails.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let broken = format!("http://{}/html/", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            while reader.read_line(&mut line).unwrap_or(0) > 0 && line != "\r\n" {
                line.clear();
            }
            // Takes in the form, so that closing does not reset the connection.
            let _ = reader.fill_buf();
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 500\r\n\r\n<html>");
        });
        let lite = r#"<a class="result-link" href="https://l.example/">Lite hit</a>"#;
        let server = serve(vec![("/lite/", 200, "text/html", lite.into())]);
        let mut endpoints = local(&server);
        endpoints.duckduckgo_html = broken;
        let search = WebSearch::with_endpoints(ResearchKeys::default(), endpoints);
        let result = search.call(&ctx(), &json!({"query": "x"}));
        assert!(result.ok, "{}", result.content);
        assert!(result.content.contains("from DuckDuckGo:"));
        assert!(result.content.contains("Lite hit"));
    }

    #[test]
    fn one_open_source_is_enough_and_count_is_honored() {
        for (stack, wiki, backend, note) in [
            (STACK, NO_WIKI, "Stack Overflow", "Wikipedia found nothing"),
            // An error that comes with status 200.
            (
                STACK,
                r#"{"error":{"code":"x"}}"#,
                "Stack Overflow",
                "Wikipedia failed (bad answer",
            ),
            (NO_STACK, WIKI, "Wikipedia", "Stack Overflow found nothing"),
            (
                "<html>busy</html>",
                WIKI,
                "Wikipedia",
                "Stack Overflow failed (bad answer",
            ),
        ] {
            let server = serve(vec![
                ("/stack", 200, "application/json", stack.into()),
                ("/wiki", 200, "application/json", wiki.into()),
                ("/", 202, "text/html", CHALLENGE.into()),
            ]);
            let result = keyless(&server).call(&ctx(), &json!({"query": "x", "count": 1}));
            let text = &result.content;
            assert!(result.ok, "{text}");
            assert!(text.contains(&format!("from {backend}:")), "{text}");
            assert!(text.contains(note), "{text}");
            assert!(text.contains("\n1. ") && !text.contains("\n2. "), "{text}");
            assert!(!text.contains("busy"), "{text}");
        }
    }

    #[test]
    fn tavily_wins_when_a_key_is_saved() {
        let reply = r#"{"answer":"Short answer.","results":[{"title":"T1","url":"https://t.example/1","content":"Body   one"}]}"#;
        let server = serve(vec![("/tavily", 200, "application/json", reply.into())]);
        let keys = ResearchKeys {
            brave: Some("b".into()),
            tavily: Some("tkey".into()),
        };
        let search = WebSearch::with_endpoints(keys, local(&server));
        let result = search.call(&ctx(), &json!({"query": "q"}));
        assert!(result.ok, "{}", result.content);
        assert!(result.content.contains("from Tavily"));
        assert!(result.content.contains("Summary: Short answer."));
        assert!(result.content.contains("Body one"));
        let seen = server.seen.lock().unwrap();
        assert!(
            seen[0]
                .to_ascii_lowercase()
                .contains("authorization: bearer tkey")
        );
        assert_eq!(seen.len(), 1);
    }

    #[test]
    fn brave_is_used_and_a_failing_key_falls_back() {
        let brave = r#"{"web":{"results":[{"title":"B <strong>1</strong>","url":"https://b.example/","description":"Desc &amp; more"}]}}"#;
        let server = serve(vec![
            ("/tavily", 401, "application/json", "{}".into()),
            ("/brave", 200, "application/json", brave.into()),
        ]);
        let keys = ResearchKeys {
            brave: Some("bkey".into()),
            tavily: Some("bad".into()),
        };
        let search = WebSearch::with_endpoints(keys, local(&server));
        let result = search.call(&ctx(), &json!({"query": "q r"}));
        assert!(result.ok, "{}", result.content);
        assert!(result.content.contains("from Brave Search"));
        assert!(result.content.contains("Tavily failed"));
        assert!(result.content.contains("B 1"));
        assert!(result.content.contains("Desc & more"));
        let seen = server.seen.lock().unwrap();
        let brave_request = seen.iter().find(|r| r.contains("/brave")).unwrap();
        assert!(brave_request.contains("q=q%20r") || brave_request.contains("q=q+r"));
        assert!(
            brave_request
                .to_ascii_lowercase()
                .contains("x-subscription-token: bkey")
        );
    }

    #[test]
    fn key_changes_count_from_the_next_search() {
        let tavily = r#"{"results":[{"title":"T","url":"https://t.example/","content":"t"}]}"#;
        let brave =
            r#"{"web":{"results":[{"title":"B","url":"https://b.example/","description":"b"}]}}"#;
        let server = serve(vec![
            ("/tavily", 200, "application/json", tavily.into()),
            ("/brave", 200, "application/json", brave.into()),
            ("/html/", 200, "text/html", DDG_PAGE.into()),
        ]);
        let saved = std::sync::Arc::new(std::sync::Mutex::new(ResearchKeys::default()));
        let source = saved.clone();
        let search =
            WebSearch::with_resolver(move || source.lock().unwrap().clone(), local(&server));

        // Each step saves these keys, then searches once with the same tool.
        for (brave, tavily, backend, header) in [
            (None, None, "DuckDuckGo", None),
            // Added.
            (
                Some("b1"),
                None,
                "Brave Search",
                Some("x-subscription-token: b1"),
            ),
            (
                Some("b1"),
                Some("t1"),
                "Tavily",
                Some("authorization: bearer t1"),
            ),
            // Replaced.
            (
                Some("b1"),
                Some("t2"),
                "Tavily",
                Some("authorization: bearer t2"),
            ),
            // Removed, and the other key replaced.
            (
                Some("b2"),
                None,
                "Brave Search",
                Some("x-subscription-token: b2"),
            ),
            (None, None, "DuckDuckGo", None),
        ] {
            *saved.lock().unwrap() = ResearchKeys {
                brave: brave.map(str::to_string),
                tavily: tavily.map(str::to_string),
            };
            server.seen.lock().unwrap().clear();
            let result = search.call(&ctx(), &json!({"query": "q"}));
            assert!(result.ok, "{}", result.content);
            assert!(
                result.content.contains(&format!("from {backend}:")),
                "{}",
                result.content
            );
            let seen = server.seen.lock().unwrap();
            assert_eq!(seen.len(), 1, "only {backend} is asked: {seen:?}");
            let request = seen[0].to_ascii_lowercase();
            match header {
                Some(header) => assert!(request.contains(&format!("{header}\r\n")), "{request}"),
                None => assert!(request.starts_with("post /html/"), "{request}"),
            }
        }
    }

    #[test]
    fn a_key_that_cannot_be_sent_is_not_quoted() {
        let server = serve(vec![("/html/", 200, "text/html", DDG_PAGE.into())]);
        let keys = ResearchKeys {
            brave: Some("brave-secret\u{200b}".into()),
            tavily: Some("tavily-secret\u{200b}".into()),
        };
        let search = WebSearch::with_endpoints(keys, local(&server));
        let result = search.call(&ctx(), &json!({"query": "q"}));
        assert!(result.ok, "{}", result.content);
        assert!(result.content.contains("Tavily failed"));
        assert!(result.content.contains("Brave Search failed"));
        assert!(!result.content.contains("secret"), "{}", result.content);
    }

    #[test]
    fn search_needs_a_query() {
        let result = WebSearch::new(ResearchKeys::default()).call(&ctx(), &json!({"query": " "}));
        assert!(!result.ok);
    }

    const ARTICLE: &str = r#"<!DOCTYPE html><html><head><title>My &amp; Page</title>
<style>body{color:red}</style><script>var secret = "<p>not text</p>";</script></head>
<body><nav><ul><li>Home</li><li>About</li></ul></nav>
<main><h1>Heading</h1><p>First paragraph with <a href="/x">a link</a> and &quot;quotes&quot; &#38; &#x41;.</p>
<ul><li>one</li><li>two</li></ul><pre>code  line
  indented</pre>
<form><input value="no"><nav>nested</nav>Subscribe now</form>
<p>Last   paragraph.</p>
<!-- a comment --></main><footer>Copyright junk</footer></body></html>"#;

    #[test]
    fn html_is_reduced_to_readable_text() {
        let page = html::extract(ARTICLE);
        assert_eq!(page.title, "My & Page");
        let text = page.text;
        assert!(text.contains("Heading"));
        assert!(text.contains("First paragraph with a link and \"quotes\" & A."));
        assert!(text.contains("* one\n* two"));
        assert!(text.contains("code  line\n  indented"));
        assert!(text.contains("Last paragraph."));
        for gone in [
            "secret",
            "not text",
            "Home",
            "Subscribe",
            "Copyright",
            "comment",
            "color:red",
            "nested",
        ] {
            assert!(
                !text.contains(gone),
                "`{gone}` should be gone from:\n{text}"
            );
        }
    }

    #[test]
    fn broken_html_still_reads() {
        let text = html::extract("<p>one < two <b>bold<p>next &unknown; & done").text;
        assert!(text.contains("one < two bold"), "{text}");
        assert!(text.contains("next &unknown; & done"), "{text}");
        assert_eq!(html::extract("plain words").text, "plain words");
        // A title that never closes is cut where a character ends, not inside one.
        let unclosed = format!("<title>a{}", "é".repeat(400));
        assert!(html::extract(&unclosed).title.starts_with("aé"));
        assert_eq!(html::extract("<script>never closed").text, "");
    }

    #[test]
    fn fetch_returns_text_and_pages_through_long_content() {
        let long = format!(
            "<html><title>Long</title><body><p>{}</p></body></html>",
            "word ".repeat(2000)
        );
        let server = serve(vec![
            ("/long", 200, "text/html; charset=utf-8", long),
            ("/plain", 200, "text/plain", "just text".into()),
            ("/data", 200, "application/json", r#"{"a":1}"#.into()),
            ("/doc.pdf", 200, "application/pdf", "%PDF-1.4 ...".into()),
            ("/pic", 200, "image/png", "xx".into()),
            ("/gone", 404, "text/plain", "no".into()),
        ]);
        let fetch = |path: &str, extra: Value| {
            let mut args = json!({"url": format!("{}{path}", server.base)});
            args.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            WebFetch.call(&ctx(), &args)
        };
        let first = fetch("/long", json!({"max_chars": 1000}));
        assert!(first.ok, "{}", first.content);
        assert!(first.content.contains("Title: Long"));
        assert!(
            first
                .content
                .contains("Showing characters 0 to 1000 of 9999"),
            "{}",
            first.content
        );
        assert!(first.content.contains("start=1000"));
        let second = fetch("/long", json!({"max_chars": 1000, "start": 9500}));
        assert!(second.ok, "{}", second.content);
        assert!(second.content.contains("the end"));
        assert!(!fetch("/long", json!({"start": 99999})).ok);
        assert!(fetch("/plain", json!({})).content.ends_with("just text"));
        assert!(fetch("/data", json!({})).content.contains(r#"{"a":1}"#));
        let pdf = fetch("/doc.pdf", json!({}));
        assert!(!pdf.ok && pdf.content.contains("PDF"));
        assert!(!fetch("/pic", json!({})).ok);
        let gone = fetch("/gone", json!({}));
        assert!(!gone.ok && gone.content.contains("404"));
    }

    #[test]
    fn fetch_refuses_other_schemes() {
        for url in ["file:///etc/passwd", "ftp://x/y", "just words"] {
            assert!(!WebFetch.call(&ctx(), &json!({"url": url})).ok);
        }
        assert!(!WebFetch.call(&ctx(), &json!({})).ok);
    }

    #[test]
    fn the_research_tools_join_the_toolbox_only_when_asked() {
        let plain = crate::Toolbox::standard();
        assert!(!plain.names().contains(&"web_search"));
        let with = crate::Toolbox::standard().with_research(ResearchKeys::default());
        assert!(with.names().contains(&"web_search"));
        assert!(with.names().contains(&"web_fetch"));
        assert!(with.specs().iter().all(|s| !s.description.is_empty()));
    }

    #[test]
    fn percent_helpers_round_trip() {
        assert_eq!(html::percent_decode("a%20b+c%2"), "a b c%2");
        assert_eq!(html::percent_encode("a b&c"), "a%20b%26c");
    }
}
