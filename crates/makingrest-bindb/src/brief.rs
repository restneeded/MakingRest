//! Compact, prioritized briefs for a binary and a goal.

use crate::facts::FactRecord;
use crate::projection;
use makingrest_wbcore::TypedFailure;
use rusqlite::Connection;

/// Renders a brief under `max_bytes`. Confirmed and goal-matching facts come first, then
/// observed, inferred, and refuted. The state of the visual data is above them. Unknown
/// binaries return `Known: none` with exit 0.
pub fn brief(
    conn: &Connection,
    binary_id: Option<&str>,
    goal: Option<&str>,
    max_bytes: usize,
) -> Result<String, TypedFailure> {
    let Some(binary_id) = binary_id else {
        return Ok("Known: none\n".into());
    };
    let mut facts = projection::facts(conn, binary_id, None)?;
    if facts.is_empty() {
        return Ok(format!("Known: none for {binary_id}\n"));
    }
    let tokens = tokens(goal.unwrap_or(""));
    facts.sort_by(|a, b| {
        let am = matches(&tokens, a);
        let bm = matches(&tokens, b);
        // Goal-matching first, then status rank, then kind/key for a stable order.
        (!am, a.status.rank(), a.kind.clone(), a.key.clone()).cmp(&(
            !bm,
            b.status.rank(),
            b.kind.clone(),
            b.key.clone(),
        ))
    });

    let mut out = format!("Binary {} ({} facts)\n", short(binary_id), facts.len());
    let visual = crate::visual::status_of(&facts);
    // Half of the budget at most, so that other facts are not crowded out.
    if let Some(text) = [visual.brief(true), visual.brief(false)]
        .into_iter()
        .find(|text| text.len() <= max_bytes / 2 && out.len() + text.len() <= max_bytes)
    {
        if visual.ready() && text == visual.brief(true) {
            // The roles are in the text already.
            facts.retain(|fact| !crate::visual::is_role(fact));
        }
        out.push_str(&text);
    }
    let mut last_kind = String::new();
    let mut included = 0usize;
    for fact in &facts {
        let line = render_line(fact);
        let kind_header = if fact.kind != last_kind {
            format!("## {}\n", fact.kind)
        } else {
            String::new()
        };
        let add = kind_header.len() + line.len();
        if out.len() + add > max_bytes {
            break;
        }
        out.push_str(&kind_header);
        out.push_str(&line);
        last_kind = fact.kind.clone();
        included += 1;
    }
    if included == 0 && max_bytes > 0 {
        // Always show the header even when the budget is tiny.
        out.truncate(char_boundary(&out, max_bytes));
    }
    if included < facts.len() && out.len() + 20 <= max_bytes {
        out.push_str(&format!("... {} more\n", facts.len() - included));
    }
    Ok(out)
}

fn render_line(fact: &FactRecord) -> String {
    let status = serde_json::to_value(fact.status)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_else(|| "inferred".into());
    let value = serde_json::to_string(&fact.value).unwrap_or_else(|_| "null".into());
    let source = fact
        .sources
        .first()
        .map(|s| format!("{}@{}", s.tool, s.version))
        .unwrap_or_else(|| match projection::is_shared(fact) {
            true => "shared".into(),
            false => "unknown-source".into(),
        });
    let stale = if fact.stale {
        format!(
            " [stale: {}]",
            fact.stale_reason.as_deref().unwrap_or("needs confirmation")
        )
    } else {
        String::new()
    };
    let carried = fact
        .carried_from
        .as_deref()
        .map(|from| format!(" [carried from {}]", short(from)))
        .unwrap_or_default();
    format!(
        "- [{status}] {} = {} | {source}{carried}{stale}\n",
        fact.key, value
    )
}

fn tokens(text: &str) -> Vec<String> {
    text.to_ascii_lowercase()
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|t| t.len() >= 2)
        .map(str::to_string)
        .collect()
}

fn matches(tokens: &[String], fact: &FactRecord) -> bool {
    if tokens.is_empty() {
        return false;
    }
    let hay = format!(
        "{} {} {}",
        fact.kind,
        fact.key,
        serde_json::to_string(&fact.value).unwrap_or_default()
    )
    .to_ascii_lowercase();
    tokens.iter().any(|t| hay.contains(t.as_str()))
}

fn short(binary_id: &str) -> &str {
    &binary_id[..binary_id.len().min(16)]
}

fn char_boundary(text: &str, max: usize) -> usize {
    if text.len() <= max {
        return text.len();
    }
    let mut n = max;
    while n > 0 && !text.is_char_boundary(n) {
        n -= 1;
    }
    n
}
