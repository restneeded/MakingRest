//! Takes private things out of text that may leave this computer, and keeps the rest readable:
//! commands, code and output stay, while paths lose all but their last part, and names,
//! addresses and secrets become a mask.
//!
//! It is a best effort filter, as `makingrest_memory::redact` is. It knows the names of this
//! computer, what `learn` found in a goal, and what private things usually look like. Where it
//! has to guess, it rather takes out too much. It cannot know a name that nothing marks as one.

use regex::{Captures, Regex};
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::collections::HashMap;
use std::net::Ipv6Addr;
use std::path::Path;
use std::sync::LazyLock;

const USER: &str = "[user]";
const HOST: &str = "[host]";
const SECRET: &str = "[redacted]";

/// The most names that are learned from text.
const MAX_LEARNED: usize = 64;
/// An environment variable whose name has one of these holds a secret.
const SECRET_ENV_WORDS: [&str; 9] = [
    "KEY",
    "TOKEN",
    "SECRET",
    "PASSWORD",
    "PASSWD",
    "PASSPHRASE",
    "CREDENTIAL",
    "COOKIE",
    "AUTH",
];
/// Words that stand where a name could and are nobody's.
const NO_NAMES: [&str; 26] = [
    "all",
    "build",
    "contact",
    "default",
    "false",
    "hello",
    "home",
    "host",
    "info",
    "localhost",
    "login",
    "mail",
    "name",
    "none",
    "noreply",
    "null",
    "public",
    "root",
    "runner",
    "server",
    "shared",
    "support",
    "test",
    "true",
    "user",
    "username",
];
/// Endings of a dotted name that make it a host. Endings that are more often a file or a
/// field, such as `rs`, `py` and `in`, are not here.
const HOST_ENDINGS: [&str; 48] = [
    "ai",
    "app",
    "arpa",
    "au",
    "biz",
    "br",
    "ca",
    "cloud",
    "cn",
    "co",
    "com",
    "corp",
    "de",
    "dev",
    "edu",
    "es",
    "eu",
    "example",
    "fr",
    "gg",
    "gov",
    "home",
    "info",
    "internal",
    "intranet",
    "invalid",
    "io",
    "it",
    "jp",
    "lan",
    "local",
    "localdomain",
    "me",
    "mil",
    "net",
    "nl",
    "onion",
    "online",
    "org",
    "ru",
    "se",
    "site",
    "test",
    "tv",
    "uk",
    "us",
    "xyz",
    "zone",
];
/// Words before a colon and a number that is no port.
const NUMBERED: [&str; 14] = [
    "address", "at", "code", "count", "error", "id", "limit", "line", "offset", "pid", "seq",
    "size", "status", "step",
];

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("scrub pattern is valid")
}

/// Also one whose end was cut off.
static PRIVATE_KEY: LazyLock<Regex> = LazyLock::new(|| {
    re(r"-----BEGIN [A-Z ]*PRIVATE KEY-----[\s\S]*?(?:-----END [A-Z ]*PRIVATE KEY-----|\z)")
});
/// A scheme has two letters at least, since one is a drive.
static URL: LazyLock<Regex> =
    LazyLock::new(|| re(r#"(?i)\b[a-z][a-z0-9+.-]+://[^\s"'<>`\\]+(?:\\/[^\s"'<>`\\]+)*"#));
/// `git@host:owner/project.git`.
static SCP: LazyLock<Regex> = LazyLock::new(|| re(r#"[\w.+-]+@[\w.-]+:[^\s"'<>`]+"#));
static EMAIL: LazyLock<Regex> = LazyLock::new(|| re(r"([\w.+%-]+)@[\w-]+(?:\.[\w-]+)*"));

/// Where a path that is not relative starts: a drive, a share, the root, or a home folder. What
/// is before it stays. A path from the root needs a second slash, so `cmd /c` is none.
static PATH_START: LazyLock<Regex> = LazyLock::new(|| {
    re(concat!(
        r#"(?i)(?:file:/+)?(?:[\\/]{2,4}[?.][\\/]+)?(?:\b|\\[nrt])[a-z]:[\\/]+|"#,
        r#"(^|[\s"'`(\[{=:,;<>|@&]|\\[nrt])"#,
        r#"(?:file:/+|~\w*[\\/]+|\$\{?home\}?[\\/]+|%\w+%[\\/]+|\$env:\w+[\\/]+|"#,
        r#"(?:/{1,2}|\\+)[^\s\\/:"'`<>|*?]+[\\/]+)"#,
    ))
});
/// The end of a path before a space: another command, or a flag.
static PATH_STOP: LazyLock<Regex> =
    LazyLock::new(|| re(r#"["`<>|\r\n:*?]|\s(?:&&?|;|--?\w)|;\s|'(?:[\s,;)\]}]|$)"#));
/// The name in a folder of users. The words after it that start with a capital belong to it.
static USER_PART: LazyLock<Regex> =
    LazyLock::new(|| re(r#"^[^\\/\s"'`<>|:,;)&]+(?: \p{Lu}[\p{L}.'-]*)*"#));
/// A folder of users inside a path that is relative, or that starts in an unusual way.
static USER_FOLDER: LazyLock<Regex> = LazyLock::new(|| {
    re(concat!(
        r#"(?i)\b((?:users|home|documents and settings)[\\/]+)"#,
        r#"(?:([^\\/\r\n"'`<>|:,;]{1,40})([\\/])|([^\\/\s"'`<>|:,;)&]+))"#,
    ))
});

const SECRET_NAME: &str = concat!(
    r"(?:api[ \t_-]?key|access[ \t_-]?key|private[ \t_-]?key|secret|token|passw(?:or)?d|",
    r"passphrase|pwd|credential|auth|cookie|session|signature|bearer|license)",
);
/// `name=value`, `name: value`, and `name is value` for a name that suggests a secret. The
/// quotes may be escaped.
static SECRET_PAIR: LazyLock<Regex> = LazyLock::new(|| {
    re(&format!(
        "{}{SECRET_NAME}{}{}",
        r"(?i)([\w.-]*",
        r#"[\w.-]*\\*["'`]?(?:[ \t]+[a-z]+){0,3}[ \t]*(?:=>|[:=]|\bis\b)\s*)"#,
        concat!(
            r#"(?:(?:bearer|basic|digest|token)[ \t]+[^\s,;"']+|\\*"[^"\r\n]*"?|"#,
            r#"'[^'\r\n]*'?|`[^`\r\n]*`?|[^\s,;&]+)"#,
        ),
    ))
});
static PASS_PAIR: LazyLock<Regex> =
    LazyLock::new(|| re(r#"(?i)\b((?:\w+_)?pass\\*["']?\s*[=:]\s*)(?:\\*"[^"\r\n]*"?|[^\s,;&]+)"#));
/// `--password value`, `-u name:value` and `Bearer value`.
static SECRET_WORD: LazyLock<Regex> = LazyLock::new(|| {
    re(concat!(
        r"(?i)((?:^|\s)--?(?:password|passwd|pass|pwd|token|api-?key|secret|access-key|u|user)|",
        r#"\bbearer)[ \t]+(?:\\*"[^"\r\n]*"?|'[^'\r\n]*'?|`[^`\r\n]*`?|[^\s"'`]+)"#,
    ))
});
static SECRET_KEY: LazyLock<Regex> =
    LazyLock::new(|| re(&format!(r"(?i){SECRET_NAME}|^(?:\w+_)?pass$")));

const NAMING: &str = concat!(
    r"(?:host|server|computer|machine|workstation|domain|peer|user|login|account)",
    r"(?:[ \t_-]?name)?",
);
/// A name given as a host, computer, or user: `host=box`, `computer "box"`.
static NAMED: LazyLock<Regex> = LazyLock::new(|| {
    re(&format!(
        r#"(?i)\b({NAMING}(?:\\*["'`]?[ \t]*[=:][ \t]*\\*["'`]?|[ \t]+["'`]))([^\s"'`,;\\]+)"#
    ))
});
static NAMED_KEY: LazyLock<Regex> = LazyLock::new(|| re(&format!(r"(?i)^(?:\w+_)?{NAMING}$")));
static MY_NAME: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i:\bmy name is)\s+(\p{L}[\p{L}'-]*(?: \p{Lu}[\p{L}'-]*)*)"));
static URL_HOST: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)\b[a-z][a-z0-9+.-]+://(?:[^\s/@]*@)?([a-z0-9][a-z0-9.-]*)"));
static SHARE: LazyLock<Regex> = LazyLock::new(|| re(r#"(?:^|[\s"'`(=])\\\\+([\w.-]+)\\"#));
/// The names a computer gets when nobody names it.
static MADE_HOST: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)\b(?:(?:desktop|laptop|win)-[a-z0-9]{5,}|ip(?:-\d{1,3}){4})\b"));
static DOTTED: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)\b(?:[a-z0-9_](?:[a-z0-9_-]*[a-z0-9_])?\.)+([a-z][a-z0-9-]*[a-z0-9])\b(?::\d{1,5}\b)?")
});
static HOST_PORT: LazyLock<Regex> = LazyLock::new(|| re(r"\b[A-Za-z][\w.-]*:\d{4,5}\b"));
static IPV4: LazyLock<Regex> =
    LazyLock::new(|| re(r"\b\d{1,3}(?:\.\d{1,3}){3}(?::\d{1,5}|/\d{1,2})?\b"));
static COLON_WORD: LazyLock<Regex> = LazyLock::new(|| re(r"[\w.:%-]*:[\w.%-]*:[\w.:%-]*"));
static MAC: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)\b[0-9a-f]{2}(?:[:-][0-9a-f]{2}){5}\b"));
static UUID: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)\b[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}\b"));
static LONG_TOKEN: LazyLock<Regex> = LazyLock::new(|| re(r"[A-Za-z0-9_+/=-]{20,}"));

/// What to take out of text besides what looks private by itself.
#[derive(Debug, Default)]
pub struct Scrubber {
    /// Each name in lower case, with what it becomes.
    masks: HashMap<String, &'static str>,
    /// All the names in one, or `None` when there are none.
    names: Option<Regex>,
    /// Values that are secret wherever they are, the longest first.
    secrets: Vec<String>,
}

impl Scrubber {
    /// Knows who is signed in, what the computer is called, and the secrets in the environment.
    pub fn for_this_computer() -> Self {
        let var = |name: &str| std::env::var(name).unwrap_or_default();
        let folder = |name: &str| {
            let path = var(name);
            let name = Path::new(&path).file_name();
            name.map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        };
        let mut hosts = vec![var("COMPUTERNAME"), var("HOSTNAME"), var("USERDOMAIN")];
        if cfg!(unix) {
            hosts.push(std::fs::read_to_string("/etc/hostname").unwrap_or_default());
        }
        let users = [
            var("USERNAME"),
            var("USER"),
            var("LOGNAME"),
            folder("USERPROFILE"),
            folder("HOME"),
        ];
        let secrets = std::env::vars_os().filter_map(|(name, value)| {
            let name = name.to_string_lossy().to_ascii_uppercase();
            let secret = SECRET_ENV_WORDS.iter().any(|word| name.contains(word));
            value.into_string().ok().filter(|_| secret)
        });
        Self::new(&users, &hosts, secrets.collect())
    }

    pub fn new(users: &[String], hosts: &[String], mut secrets: Vec<String>) -> Self {
        // A short value, such as `true`, is a setting and is in ordinary text.
        secrets.retain(|value| value.len() >= 8);
        secrets.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        secrets.dedup();
        let mut scrubber = Self {
            secrets,
            ..Self::default()
        };
        let users = users.iter().map(|name| (name, USER));
        for (name, mask) in users.chain(hosts.iter().map(|name| (name, HOST))) {
            let name = name.trim();
            if name.chars().count() >= 2 {
                scrubber.masks.entry(name.to_lowercase()).or_insert(mask);
            }
        }
        scrubber.build();
        scrubber
    }

    /// Finds the names of people and computers that `text` gives away, so that they are also
    /// taken out where nothing around them says what they are.
    pub fn learn(&mut self, text: &str) {
        let mut found: Vec<(String, &'static str)> = Vec::new();
        for part in USER_FOLDER.captures_iter(text) {
            // `src/home/page.tsx` has no user. A folder of users is near the root.
            let before = &text[..part.get_match().start()];
            let near_root = before.ends_with(['/', '\\'])
                && before
                    .trim_end_matches(['/', '\\'])
                    .rsplit(|c: char| c.is_whitespace() || "\"'`(=".contains(c))
                    .next()
                    .is_some_and(|start| {
                        start.is_empty()
                            || start.ends_with(':')
                            || start.len() <= 6 && start.starts_with(['/', '\\'])
                    });
            if near_root && let Some(name) = part.get(2).or_else(|| part.get(4)) {
                found.push((name.as_str().to_string(), USER));
            }
        }
        let named = |c: &Captures| {
            let word = c[1].to_ascii_lowercase();
            let person = ["user", "login", "account"];
            let person = person.iter().any(|start| word.starts_with(start));
            (c[2].to_string(), if person { USER } else { HOST })
        };
        let first = |c: &Captures| c[1].to_string();
        found.extend(NAMED.captures_iter(text).map(|c| named(&c)));
        found.extend(EMAIL.captures_iter(text).map(|c| (first(&c), USER)));
        found.extend(MY_NAME.captures_iter(text).map(|c| (first(&c), USER)));
        found.extend(URL_HOST.captures_iter(text).map(|c| (first(&c), HOST)));
        found.extend(SHARE.captures_iter(text).map(|c| (first(&c), HOST)));
        for (name, mask) in found {
            self.add(&name, mask);
            // `Ada Lovelace` and `ada.lovelace` are also called by one of the two.
            if mask == USER {
                for part in name.split([' ', '.', '_', '-', '+']) {
                    if part.chars().count() >= 4 {
                        self.add(part, mask);
                    }
                }
            }
        }
        self.build();
    }

    fn add(&mut self, name: &str, mask: &'static str) {
        let name = name
            .trim_matches(|c: char| !c.is_alphanumeric())
            .to_lowercase();
        if self.masks.len() < MAX_LEARNED
            && name.chars().count() >= 3
            && name.chars().any(char::is_alphabetic)
            && !NO_NAMES.contains(&name.as_str())
        {
            self.masks.entry(name).or_insert(mask);
        }
    }

    fn build(&mut self) {
        let mut names: Vec<&String> = self.masks.keys().collect();
        // The longest first, so a name inside another does not leave the rest of it.
        names.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        let parts: Vec<String> = names
            .into_iter()
            .map(|name| {
                let escaped = regex::escape(name);
                // A short name is inside many ordinary words, so it must stand alone.
                if name.chars().count() >= 4 {
                    escaped
                } else {
                    format!(r"(?-u:\b){escaped}(?-u:\b)")
                }
            })
            .collect();
        self.names = (!parts.is_empty()).then(|| re(&format!("(?i){}", parts.join("|"))));
    }

    fn names<'t>(&self, text: &'t str) -> Cow<'t, str> {
        let Some(names) = &self.names else {
            return text.into();
        };
        names.replace_all(text, |c: &Captures| {
            let mask = self.masks.get(&c[0].to_lowercase());
            mask.copied().unwrap_or(USER)
        })
    }

    /// The text without what is private in it.
    pub fn text(&self, text: &str) -> String {
        let mut text = Cow::Borrowed(text);
        // By value first, since a secret can have a slash in it and be taken for a path.
        for secret in &self.secrets {
            if text.contains(secret.as_str()) {
                text = text.replace(secret.as_str(), SECRET).into();
            }
        }
        let text = PRIVATE_KEY.replace_all(&text, "[redacted private key]");
        let text = URL.replace_all(&text, |c: &Captures| {
            let file = c[0].to_ascii_lowercase().starts_with("file:");
            if file {
                c[0].to_string()
            } else {
                "[url]".into()
            }
        });
        // Paths before secrets. A secret ends at a space and a path does not, so taking
        // `token=C:\My Files\x` for a secret would leave the end of the path.
        let text = without_paths(&text);
        let text = USER_FOLDER.replace_all(&text, |c: &Captures| {
            format!("{}{USER}{}", &c[1], c.get(3).map_or("", |m| m.as_str()))
        });
        let text = makingrest_memory::redact(&text);
        let text = SECRET_PAIR.replace_all(text.as_str(), "${1}[redacted]");
        let text = PASS_PAIR.replace_all(&text, "${1}[redacted]");
        let text = SECRET_WORD.replace_all(&text, "${1} [redacted]");
        let text = SCP.replace_all(&text, "[url]");
        let text = EMAIL.replace_all(&text, "[email]");
        let text = MAC.replace_all(&text, "[address]");
        let text = IPV4.replace_all(&text, "[ip]");
        let text = COLON_WORD.replace_all(&text, |c: &Captures| {
            if holds_ipv6(&c[0]) {
                "[ip]".into()
            } else {
                c[0].to_string()
            }
        });
        let text = NAMED.replace_all(&text, "${1}[name]");
        let text = MADE_HOST.replace_all(&text, HOST);
        let text = DOTTED.replace_all(&text, |c: &Captures| {
            if HOST_ENDINGS.contains(&c[1].to_ascii_lowercase().as_str()) {
                HOST.into()
            } else {
                c[0].to_string()
            }
        });
        let text = HOST_PORT.replace_all(&text, |c: &Captures| {
            let word = c[0].rsplit_once(':').map_or("", |(word, _)| word);
            // `main.rs:1234` is a line of a file. The dotted hosts are gone by now.
            if word.contains('.') || NUMBERED.contains(&word.to_ascii_lowercase().as_str()) {
                c[0].to_string()
            } else {
                HOST.into()
            }
        });
        let text = UUID.replace_all(&text, "[id]");
        let text = LONG_TOKEN.replace_all(&text, |c: &Captures| {
            if is_long_secret(&c[0]) {
                SECRET.into()
            } else {
                c[0].to_string()
            }
        });
        self.names(&text).into_owned()
    }

    /// The same for each text in a JSON value. Here a key says what its value is, and the
    /// escapes of the JSON text cannot hide anything.
    pub fn json(&self, value: &Value) -> Value {
        match value {
            Value::String(text) => self.text(text).into(),
            Value::Array(items) => items.iter().map(|item| self.json(item)).collect(),
            Value::Object(map) => {
                let mut out = Map::new();
                for (key, value) in map {
                    let plain = value.is_null() || value.is_boolean();
                    let value = if !plain && SECRET_KEY.is_match(key) {
                        SECRET.into()
                    } else if value.is_string() && NAMED_KEY.is_match(key) {
                        "[name]".into()
                    } else {
                        self.json(value)
                    };
                    out.insert(self.text(key), value);
                }
                out.into()
            }
            other => other.clone(),
        }
    }
}

/// Takes the folders out of each path and leaves its last part, which is most often a file.
fn without_paths(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut from = 0;
    while let Some(found) = PATH_START.captures_at(text, from) {
        let start = found.get_match();
        let before = found.get(1).map_or(start.start(), |lead| lead.end());
        out.push_str(&text[from..before]);
        out.push_str("[path]/");
        // Names of folders can have spaces, so all up to the last slash is taken as folders,
        // which takes some words after a path too and never leaves half a name.
        let rest = &text[start.end()..];
        let end = PATH_STOP.find(rest).map_or(rest.len(), |stop| stop.start());
        let folders = rest[..end].rfind(['/', '\\']).map_or(0, |at| at + 1);
        from = start.end() + folders;
        let last = text[before..from].trim_end_matches(['/', '\\']);
        let last = last.rsplit(['/', '\\']).next().unwrap_or("");
        let of_users = ["users", "home", "documents and settings"];
        if of_users.contains(&last.to_lowercase().as_str())
            && let Some(name) = USER_PART.find(&text[from..])
        {
            out.push_str(USER);
            from += name.end();
        }
    }
    out.push_str(&text[from..]);
    out
}

/// Whether a run of letters and digits is a key, a hash, or an id, and not a long name or a
/// relative path, whose parts are words that at most start or end in a number.
fn is_long_secret(text: &str) -> bool {
    let is_word = |part: &str| {
        let digits = part.bytes().filter(u8::is_ascii_digit).count();
        let changes = part
            .as_bytes()
            .windows(2)
            .filter(|w| w[0].is_ascii_digit() != w[1].is_ascii_digit())
            .count();
        let offset = part
            .strip_prefix("0x")
            .is_some_and(|hex| hex.len() <= 16 && hex.bytes().all(|b| b.is_ascii_hexdigit()));
        offset || part.len() < 32 && (digits == 0 || changes <= 1 && digits <= 8)
    };
    // A line of dashes is long too.
    let any = text.bytes().any(|b| b.is_ascii_alphanumeric());
    any && !text.split(['_', '-', '/', '+', '=']).all(is_word)
}

/// Whether a word with colons is an IPv6 address, or has one after a name or before a port,
/// as in `peer:fe80::1`.
fn holds_ipv6(word: &str) -> bool {
    let word = word.split('%').next().unwrap_or("");
    let parts: Vec<&str> = word.trim_end_matches(['.', '-']).split(':').collect();
    let is_address = |parts: &[&str]| {
        let text = parts.join(":");
        text.bytes().any(|b| b.is_ascii_hexdigit()) && text.parse::<Ipv6Addr>().is_ok()
    };
    (0..parts.len().min(3)).any(|from| {
        (0..3).any(|less| {
            let to = parts.len().saturating_sub(less);
            to > from && is_address(&parts[from..to])
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn scrubber() -> Scrubber {
        let secrets = vec!["plain/value here".into(), "short".into()];
        Scrubber::new(
            &["Admin".into(), "rosalind".into(), "al".into()],
            &["WORKBOX9".into()],
            secrets,
        )
    }

    #[track_caller]
    fn cleans(cases: &[(&str, &str)]) {
        for (text, wanted) in cases {
            assert_eq!(scrubber().text(text), *wanted, "{text}");
        }
    }

    #[test]
    fn a_path_keeps_only_its_last_part() {
        cleans(&[
            (
                r"type C:\Users\Admin\My Game\src\main.rs",
                "type [path]/main.rs",
            ),
            (
                r"open C:\\Users\\bob\\x.txt: denied",
                "open [path]/x.txt: denied",
            ),
            (r"open c:/Users/bob/x: denied", "open [path]/x: denied"),
            (r"open \\?\C:\Users\bob\x: denied", "open [path]/x: denied"),
            (r"open \\nas\my share\x: denied", "open [path]/x: denied"),
            (r"open %APPDATA%\my dir\f.log", "open [path]/f.log"),
            (r"gc $env:TEMP\my dir\f.log", "gc [path]/f.log"),
            ("open ~/my dir/f.log", "open [path]/f.log"),
            ("open file:///home/bob/f.log", "open [path]/f.log"),
            ("cat '/srv/my data/x' | wc", "cat '[path]/x' | wc"),
            (r"cd C:\Users\bob && dir", "cd [path]/[user] && dir"),
            (r"dir C:\Users\Jo Doe", "dir [path]/[user]"),
            ("ls /home/bob", "ls [path]/[user]"),
            (
                r"copy C:\one two\a.txt D:\three four\b.txt",
                "copy [path]/a.txt [path]/b.txt",
            ),
            ("cc -L/home/bob/lib", "cc -L/home/[user]/lib"),
            ("in ../Users/bob/notes.md", "in ../Users/[user]/notes.md"),
            (
                "at C:\\game dir\\a.rs:12:5\nnext",
                "at [path]/a.rs:12:5\nnext",
            ),
        ]);
    }

    #[test]
    fn ordinary_commands_and_code_stay() {
        for text in [
            "cargo test -p makingrest-core --lib diagnostics",
            "cmd /c dir /s /b src",
            "error[E0425]: cannot find value `x` in this scope",
            "  --> src/supervisor/tests/a_long_name_2.rs:1234:17",
            "self.steps += 1; // read and/or write\nstd::fs::read(\"a.txt\")",
            "test result: ok. 13 passed; 0 failed; finished in 1.25s at 12:30:45",
            "fault at engine.dll+0x00000001402a3b4c: c0000005",
            "--------------------------------------",
            "exit code 101\nline:1200 pid:4242",
        ] {
            assert_eq!(scrubber().text(text), text);
        }
    }

    #[test]
    fn addresses_and_names_are_taken_out() {
        cleans(&[
            ("ping 10.0.0.7 now", "ping [ip] now"),
            ("ping 10.0.0.7:8443 now", "ping [ip] now"),
            ("ping fe80::7%eth0 now", "ping [ip] now"),
            ("ping [2001:db8::7]:443 now", "ping [[ip]]:443 now"),
            ("arp aa:bb:cc:dd:ee:07", "arp [address]"),
            ("arp AA-BB-CC-DD-EE-07", "arp [address]"),
            ("get https://bob:pw@corp.zone/a?b=c now", "get [url] now"),
            ("mail x07@corp.example now", "mail [email] now"),
            ("clone git@example.org:bob/x.git", "clone [url]"),
            ("ssh build07.corp.example", "ssh [host]"),
            ("ssh gamepc07:43655", "ssh [host]"),
            ("on DESKTOP-AB12C07", "on [host]"),
            ("on workbox9 as ROSALIND", "on [host] as [user]"),
            (r"whoami\nadmin", r"whoami\n[user]"),
            (
                "al has no access, although",
                "[user] has no access, although",
            ),
            (
                "host=build07 and user: 'x07'",
                "host=[name] and user: '[name]'",
            ),
        ]);
    }

    #[test]
    fn secrets_are_taken_out() {
        for text in [
            "password=zq9",
            "password = \"zq9 zq9\"",
            r#"echo "{\"api_key\": \"zq9 zq9\"}""#,
            "Authorization: Basic zq9",
            "the password is zq9",
            "run --token zq9 now",
            "curl -u bob:zq9 x",
            "DB_PASS=zq9",
            "MY_SECRET_THING=zq9;x",
            "got zq9Lm3Xp7Rw2zq9Lm3Xp7Rw2 back",
            "jwt eyJhbGciOizq9.eyJzdWIizq9zq9.c2lnbmF0zq9zq9",
            r"token=C:\Users\Zed zq9\x",
            "read /etc/a.ini password: zq9",
            "-----BEGIN RSA PRIVATE KEY-----\nzq9\nzq9",
            "id 123e4567-e89b-12d3-a456-426614zq9174 at zq9Lm3Xp7Rw2zq9Lm3Xp7Rw2",
        ] {
            let out = scrubber().text(text);
            let left = out.contains("Lm3") || out.contains("zq9") && !text.starts_with("id ");
            assert!(!left, "{text} -> {out}");
        }
        cleans(&[
            ("use plain/value here ok", "use [redacted] ok"),
            ("short", "short"),
            (
                "commit 0123456789abcdef0123456789abcdef01234567",
                "commit [redacted]",
            ),
            ("id 123e4567-e89b-12d3-a456-426614174000", "id [id]"),
        ]);
    }

    #[test]
    fn names_in_a_goal_are_taken_out_everywhere() {
        let mut scrubber = Scrubber::default();
        scrubber.learn(concat!(
            r"Fix C:\Users\Ada Lovelace\game\x.cpp and /home/kim/y, ask grace.hopper@corp.example, ",
            r"use https://ci.acme.widgets/job and \\nas01\drop, user: turing. Edit src/home/page.tsx",
        ));
        assert_eq!(
            scrubber.text("lovelace, Kim, Hopper, ci.acme.widgets, NAS01, turing_pc, page"),
            "[user], [user], [user], [host], [host], [user]_pc, page"
        );
        // Words that are nobody's name are not learned.
        scrubber.learn("user: test on server: localhost, /home/user/x");
        assert_eq!(
            scrubber.text("test the user on localhost"),
            "test the user on localhost"
        );
    }

    #[test]
    fn json_goes_by_its_keys_too() {
        let value = json!({
            "command": "type C:\\Users\\Admin\\a.txt", "api_key": ["zq9"], "user": "bob",
            "pass": "zq9", "steps": [1, true, null], "rosalind": {"path": "/home/bob/b.txt"},
        });
        let wanted = json!({
            "command": "type [path]/a.txt", "api_key": "[redacted]", "user": "[name]",
            "pass": "[redacted]", "steps": [1, true, null], "[user]": {"path": "[path]/b.txt"},
        });
        assert_eq!(scrubber().json(&value), wanted);
    }
}
