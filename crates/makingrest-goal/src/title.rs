//! The name a person gave a run. It stands in for the goal in lists and headings and
//! changes nothing else: the goal, the contract, and the conversation stay as they were.
//!
//! It is kept in a file in the run's folder as well as in the task store. A run that is
//! going owns its event log, so nobody else can add to that, and a store rebuilt from the
//! logs reads the name back from this file.

use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

/// The file in a run's folder that holds its name.
pub const TITLE_FILE: &str = "title";
/// Longest name kept, in characters.
pub const TITLE_MAX: usize = 120;

/// A name as it is kept: on one line, without space around it, and not too long. None when
/// nothing is left, which means the run goes by its goal.
pub fn clean_title(text: &str) -> Option<String> {
    let line: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let kept: String = line.trim().chars().take(TITLE_MAX).collect();
    // A cut can leave a space, or the joiner of an emoji whose other half is gone.
    let kept = kept.trim_end_matches(|c: char| c.is_whitespace() || c == '\u{200d}');
    (!kept.is_empty()).then(|| kept.to_string())
}

/// The name kept in a run's folder, or None when it has none.
pub fn read_title(run_dir: &Path) -> io::Result<Option<String>> {
    match std::fs::read_to_string(run_dir.join(TITLE_FILE)) {
        Ok(text) => Ok(clean_title(&text)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Puts a name in a run's folder, whole or not at all, or takes it away.
pub fn write_title(run_dir: &Path, title: Option<&str>) -> io::Result<()> {
    let path = run_dir.join(TITLE_FILE);
    let Some(title) = title else {
        return match std::fs::remove_file(&path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    };
    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);
    let temp = run_dir.join(format!(
        "{TITLE_FILE}.{}.{}.tmp",
        std::process::id(),
        NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
    ));
    let result = std::fs::write(&temp, title).and_then(|()| std::fs::rename(&temp, &path));
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_title_is_trimmed_kept_on_one_line_and_capped_by_characters() {
        assert_eq!(clean_title("  Aim menu \n").as_deref(), Some("Aim menu"));
        assert_eq!(clean_title("one\r\ntwo").as_deref(), Some("one  two"));
        for empty in ["", "   ", "\u{3000}\t\n"] {
            assert_eq!(clean_title(empty), None, "{empty:?}");
        }
        let name = "Меню 日本語 🎮 é";
        assert_eq!(clean_title(name).as_deref(), Some(name));
        let long = clean_title(&"🎮".repeat(500)).unwrap();
        assert_eq!(long, "🎮".repeat(TITLE_MAX));
        // The cut falls on a space, and inside a joined emoji.
        let spaced = format!("{} tail", "a".repeat(TITLE_MAX - 1));
        assert_eq!(clean_title(&spaced).unwrap(), "a".repeat(TITLE_MAX - 1));
        let joined = format!("{}👩\u{200d}💻", "a".repeat(TITLE_MAX - 2));
        assert_eq!(
            clean_title(&joined).unwrap(),
            format!("{}👩", "a".repeat(TITLE_MAX - 2))
        );
    }

    #[test]
    fn a_title_file_is_replaced_whole_and_taken_away() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read_title(dir.path()).unwrap(), None);
        write_title(dir.path(), None).unwrap();
        write_title(dir.path(), Some("First")).unwrap();
        write_title(dir.path(), Some("Second 🎮")).unwrap();
        assert_eq!(
            read_title(dir.path()).unwrap().as_deref(),
            Some("Second 🎮")
        );
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        write_title(dir.path(), None).unwrap();
        assert_eq!(read_title(dir.path()).unwrap(), None);
    }
}
