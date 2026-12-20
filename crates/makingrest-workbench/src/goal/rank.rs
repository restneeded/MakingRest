//! Token-overlap and type-aware scoring. No game titles or names live here.

/// Splits a goal into lowercase tokens (len >= 2).
pub fn tokens(text: &str) -> Vec<String> {
    text.to_ascii_lowercase()
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|t| t.len() >= 2)
        .map(str::to_string)
        .collect()
}

/// Scores a candidate class/field against the goal. Higher is better.
pub fn score(goal: &str, class: &str, field: &str, ty: &str) -> f64 {
    let goal_tokens = tokens(goal);
    let field_l = field.to_ascii_lowercase();
    let class_l = class.to_ascii_lowercase();
    let ty_l = ty.to_ascii_lowercase();
    let mut score = 0.0f64;
    for token in &goal_tokens {
        if field_l == *token {
            score += 12.0;
        } else if field_l.contains(token.as_str()) {
            score += 8.0;
        }
        if class_l.contains(token.as_str()) {
            score += 3.0;
        }
        if ty_l.contains(token.as_str()) {
            score += 1.0;
        }
    }
    // Numeric types are more likely to be a goal value than byte blobs.
    score += match ty_l.as_str() {
        "f32" | "f64" | "u32" | "i32" | "u64" | "i64" | "u16" | "i16" | "u8" | "i8" => 1.0,
        "bytes" | "cstr" | "wstr" => -0.5,
        _ => 0.0,
    };
    score
}

/// Whether a goal mentions a numeric-range word (used to favor numeric fields).
pub fn wants_numeric(goal: &str) -> bool {
    let g = goal.to_ascii_lowercase();
    [
        "health", "ammo", "money", "gold", "score", "timer", "count", "speed", "armor",
    ]
    .iter()
    .any(|w| g.contains(w))
}
