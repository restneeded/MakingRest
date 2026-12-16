//! Where run data is kept, and how runs are named.
//!
//! The state directory is chosen in this order:
//! 1. `MAKINGREST_HOME`, if set.
//! 2. On Windows, `%LOCALAPPDATA%\MakingRest`.
//! 3. Elsewhere, `$XDG_STATE_HOME/makingrest`, or `~/.local/state/makingrest`.
//!
//! Each run gets `<state dir>/runs/<run id>/events.jsonl`.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const HOME_ENV: &str = "MAKINGREST_HOME";

pub fn default_state_dir() -> Option<PathBuf> {
    state_dir_from(
        std::env::var_os(HOME_ENV),
        std::env::var_os("LOCALAPPDATA"),
        std::env::var_os("XDG_STATE_HOME"),
        std::env::var_os("HOME"),
    )
}

fn state_dir_from(
    home_override: Option<OsString>,
    local_app_data: Option<OsString>,
    xdg_state_home: Option<OsString>,
    home: Option<OsString>,
) -> Option<PathBuf> {
    let set = |value: Option<OsString>| value.filter(|v| !v.is_empty()).map(PathBuf::from);
    if let Some(dir) = set(home_override) {
        return Some(dir);
    }
    if cfg!(windows) {
        return set(local_app_data).map(|p| p.join("MakingRest"));
    }
    set(xdg_state_home)
        .map(|p| p.join("makingrest"))
        .or_else(|| set(home).map(|p| p.join(".local").join("state").join("makingrest")))
}

pub fn runs_dir(state_dir: &Path) -> PathBuf {
    state_dir.join("runs")
}

pub fn run_dir(state_dir: &Path, run_id: &str) -> PathBuf {
    runs_dir(state_dir).join(run_id)
}

/// A run that a planner started as one of its executors, in a process of its own, has
/// this file in its folder, holding the planner's run id. Lists of runs leave such runs
/// out, because the planner's run shows them.
pub const EXECUTOR_MARK: &str = "executor_of";
/// The file in a run's folder that asks it to stop, which `makingrest stop` and the
/// app's Stop buttons write.
pub const STOP_FILE: &str = "stop";

/// Whether `run_id` is an executor run that a planner started in a process of its own.
pub fn is_executor_run(state_dir: &Path, run_id: &str) -> bool {
    run_dir(state_dir, run_id).join(EXECUTOR_MARK).is_file()
}

/// Removes the folders of runs older than the newest `keep`, except those `keep_run` says
/// to keep (a run that can still be resumed, say). Executor runs a planner started in
/// processes of their own go with their planner and do not count. Returns the removed
/// run ids, oldest first.
pub fn prune_runs(state_dir: &Path, keep: usize, keep_run: impl Fn(&str) -> bool) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(runs_dir(state_dir)) else {
        return Vec::new();
    };
    let mut ids: Vec<String> = entries
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    ids.sort();
    let (executors, planners): (Vec<String>, Vec<String>) = ids
        .into_iter()
        .partition(|id| is_executor_run(state_dir, id));
    let old = planners.len().saturating_sub(keep);
    let mut removed = Vec::new();
    for id in &planners[..old] {
        if keep_run(id) {
            continue;
        }
        if std::fs::remove_dir_all(run_dir(state_dir, id)).is_err() {
            continue;
        }
        for executor in &executors {
            let mark = run_dir(state_dir, executor).join(EXECUTOR_MARK);
            if std::fs::read_to_string(&mark).is_ok_and(|planner| planner.trim() == id) {
                let _ = std::fs::remove_dir_all(run_dir(state_dir, executor));
            }
        }
        removed.push(id.clone());
    }
    removed
}

pub fn events_path(state_dir: &Path, run_id: &str) -> PathBuf {
    run_dir(state_dir, run_id).join("events.jsonl")
}

/// A run id such as `20261207T143100Z-3f2a`: the UTC start time, so ids sort by age, plus
/// a short suffix so two runs started in the same second do not collide.
pub fn new_run_id() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let secs = now.as_secs() as i64;
    let (year, month, day) = civil_from_days(secs.div_euclid(86_400));
    let in_day = secs.rem_euclid(86_400);
    let suffix = (now.subsec_nanos() ^ std::process::id().wrapping_mul(2_654_435_761)) & 0xffff;
    format!(
        "{year:04}{month:02}{day:02}T{:02}{:02}{:02}Z-{suffix:04x}",
        in_day / 3600,
        (in_day % 3600) / 60,
        in_day % 60
    )
}

/// Converts days since 1970-01-01 to a (year, month, day) date in the proleptic Gregorian
/// calendar. This is Howard Hinnant's `civil_from_days`.
pub fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = (if z >= 0 { z } else { z - 146_096 }) / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    (if month <= 2 { year + 1 } else { year }, month, day)
}

/// The user's Desktop folder, used by the app when a run names no work folder.
///
/// On Windows this asks the shell for the Desktop known folder, so a Desktop redirected
/// to OneDrive is found. Elsewhere it uses the XDG desktop folder, then `~/Desktop`, then
/// the home folder.
pub fn desktop_dir() -> Option<PathBuf> {
    if let Some(dir) = dirs::desktop_dir().filter(|d| d.is_dir()) {
        return Some(dir);
    }
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)?;
    let desktop = home.join("Desktop");
    Some(if desktop.is_dir() { desktop } else { home })
}

#[cfg(test)]
mod tests {

    #[test]
    fn old_runs_are_pruned_with_their_executors_and_kept_ones_stay() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path();
        for id in [
            "20260101T000000Z-a",
            "20260102T000000Z-b",
            "20260103T000000Z-c",
            "20260104T000000Z-d",
        ] {
            std::fs::create_dir_all(run_dir(state, id)).unwrap();
        }
        let exec = "20260101T000000Z-a-x1";
        std::fs::create_dir_all(run_dir(state, exec)).unwrap();
        std::fs::write(
            run_dir(state, exec).join(EXECUTOR_MARK),
            "20260101T000000Z-a",
        )
        .unwrap();
        let removed = prune_runs(state, 2, |id| id.ends_with("-b"));
        assert_eq!(removed, ["20260101T000000Z-a"]);
        assert!(!run_dir(state, exec).exists());
        assert!(run_dir(state, "20260102T000000Z-b").exists());
        assert!(run_dir(state, "20260104T000000Z-d").exists());
        assert!(prune_runs(state, 0, |_| true).is_empty());
    }
    use super::*;

    #[test]
    fn civil_dates_match_known_days() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(10_957), (2000, 1, 1));
        assert_eq!(civil_from_days(11_016), (2000, 2, 29));
        assert_eq!(civil_from_days(19_723), (2024, 1, 1));
        assert_eq!(civil_from_days(-1), (1969, 12, 31));
    }

    #[test]
    fn run_ids_have_the_expected_shape() {
        let id = new_run_id();
        assert_eq!(id.len(), "20261207T143100Z-3f2a".len(), "{id}");
        assert_eq!(&id[8..9], "T");
        assert_eq!(&id[15..17], "Z-");
        assert!(id[..8].chars().all(|c| c.is_ascii_digit()));
    }

    #[test]
    fn override_wins_then_platform_default() {
        let home = state_dir_from(
            Some("/custom".into()),
            Some("C:/LAD".into()),
            Some("/xdg".into()),
            Some("/h".into()),
        );
        assert_eq!(home, Some(PathBuf::from("/custom")));
        let platform = state_dir_from(
            Some("".into()),
            Some("C:/LAD".into()),
            Some("/xdg".into()),
            Some("/h".into()),
        );
        if cfg!(windows) {
            assert_eq!(platform, Some(PathBuf::from("C:/LAD").join("MakingRest")));
        } else {
            assert_eq!(platform, Some(PathBuf::from("/xdg").join("makingrest")));
            let no_xdg = state_dir_from(None, None, None, Some("/h".into()));
            assert_eq!(no_xdg, Some(PathBuf::from("/h/.local/state/makingrest")));
        }
    }

    #[test]
    fn run_paths_nest_under_runs() {
        let p = events_path(Path::new("base"), "r1");
        assert_eq!(
            p,
            Path::new("base")
                .join("runs")
                .join("r1")
                .join("events.jsonl")
        );
    }
}
