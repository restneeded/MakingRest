//! Updates the app from its public GitHub releases, when the person asks for it.
//!
//! A check reads the latest release and its `SHA256SUMS.txt`. A download goes to a `.part`
//! file, which gets the installer's name only once its size and checksum are right, so a
//! cancelled or broken download is never taken for an installer. The installer is checked
//! once more right before it is started, and the app closes so its files can be replaced.
//!
//! The installer shows no window. It writes how it goes to `install.log` beside the download,
//! as installer/hooks.nsh describes. The app closes once that file says the install began, and
//! the app that opens afterwards reads there how it ended.
//!
//! The DMA helper runs on another PC and has its own installer. It is not updated here.

use makingrest_payload::sha256_file;
use semver::Version;
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

const LATEST: &str = "https://api.github.com/repos/restneeded/MakingRest/releases/latest";
const DOWNLOADS: &str = "https://github.com/restneeded/MakingRest/releases/download";
const SUMS: &str = "SHA256SUMS.txt";
/// What the installer writes. It stays while the installed files are not complete.
const LOG: &str = "install.log";
/// The log of the install before, once it was read.
const OLD_LOG: &str = "last-install.log";
/// The most that is read of the release description and of the checksum list.
const MAX_TEXT: u64 = 4 * 1024 * 1024;

/// Whether this build can be replaced by the released installer.
pub const SUPPORTED: bool = cfg!(all(windows, target_arch = "x86_64"));

/// Where releases come from. Tests answer in its place.
pub trait Source: Send + Sync {
    fn get(&self, url: &str) -> Result<Box<dyn Read + Send>, String>;
}

/// Starts an installer with the log it writes, and returns once the install began.
type Launch = Box<dyn Fn(&Path, &Path) -> Result<(), String> + Send + Sync>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    /// Nothing was checked yet.
    Idle,
    Checking,
    /// The latest release is not newer than this app.
    Current,
    Available,
    Downloading,
    Cancelling,
    Verifying,
    /// The installer is downloaded and its checksum is right.
    Ready,
    Installing,
}

#[derive(Clone, Debug, Serialize)]
pub struct UpdateStatus {
    pub supported: bool,
    pub phase: Phase,
    pub current: String,
    /// The version of the latest release, once it was read.
    pub latest: Option<String>,
    pub received: u64,
    pub size: u64,
    /// Why the last step did not work.
    pub error: Option<String>,
    /// How the install that ended before this start of the app went.
    pub last: Option<LastInstall>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct LastInstall {
    pub version: String,
    pub ok: bool,
    /// Why it failed, or what is not right although it worked.
    pub message: Option<String>,
    /// The file with everything the installer said.
    pub log: String,
}

/// A newer release, with what its installer has to be.
#[derive(Clone, Debug)]
struct Offer {
    version: Version,
    file: String,
    size: u64,
    sha256: String,
}

struct State {
    phase: Phase,
    latest: Option<Version>,
    offer: Option<Offer>,
    received: u64,
    error: Option<String>,
    last: Option<LastInstall>,
    /// The files of this very version are not complete, so it is offered again.
    broken: bool,
}

pub struct Updater {
    dir: PathBuf,
    current: Version,
    source: Box<dyn Source>,
    launch: Launch,
    state: Mutex<State>,
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    size: u64,
}

enum Stop {
    Cancelled,
    Failed(String),
}

impl Updater {
    pub fn new() -> Self {
        let current = Version::parse(env!("CARGO_PKG_VERSION")).expect("the app has a version");
        Self::with(update_dir(), current, Box::new(GitHub), Box::new(launch))
    }

    fn with(dir: PathBuf, current: Version, source: Box<dyn Source>, launch: Launch) -> Self {
        Self {
            dir,
            current,
            source,
            launch,
            state: Mutex::new(State {
                phase: Phase::Idle,
                latest: None,
                offer: None,
                received: 0,
                error: None,
                last: None,
                broken: false,
            }),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn status(&self) -> UpdateStatus {
        let state = self.state();
        UpdateStatus {
            supported: SUPPORTED,
            phase: state.phase,
            current: self.current.to_string(),
            latest: state.latest.as_ref().map(Version::to_string),
            received: state.received,
            size: state.offer.as_ref().map_or(0, |o| o.size),
            error: state.error.clone(),
            last: state.last.clone(),
        }
    }

    /// Reads how an install went that ended before this start of the app. True while one is
    /// still going on, as when the app was opened by hand during it: then ask again.
    pub fn settle(&self) -> bool {
        let path = self.dir.join(LOG);
        let Ok(text) = read_log(&path) else {
            self.settled();
            return false;
        };
        let log = InstallLog::parse(&text);
        if is_written(&path) {
            let mut state = self.state();
            state.phase = Phase::Installing;
            state.latest = log.map(|l| l.version);
            return true;
        }
        self.settled();
        // One of another copy of the app, or of an install that never began, says nothing here.
        let log = log.filter(|l| !l.ok || l.version == self.current);
        let keep = log
            .as_ref()
            .is_some_and(|l| l.incomplete && !is_newer(&self.current, &l.version));
        let kept = if keep {
            path
        } else {
            let old = self.dir.join(OLD_LOG);
            let _ = fs::rename(&path, &old);
            old
        };
        if let Some(log) = log {
            let mut state = self.state();
            state.broken = keep && !is_newer(&log.version, &self.current);
            state.last = Some(LastInstall {
                version: log.version.to_string(),
                ok: log.ok,
                message: log.message,
                log: kept.display().to_string(),
            });
        }
        false
    }

    /// Ends what `settle` showed as going on.
    fn settled(&self) {
        let mut state = self.state();
        if state.phase == Phase::Installing {
            state.phase = Phase::Idle;
            state.latest = None;
        }
    }

    /// Whether a release is worth installing over this app.
    fn wants(&self, version: &Version) -> bool {
        is_newer(version, &self.current)
            || (self.state().broken && !is_newer(&self.current, version))
    }

    /// Reads the latest release. Does nothing while another step is going on.
    pub fn check(&self) -> UpdateStatus {
        let before = {
            let mut state = self.state();
            let before = state.phase;
            if !matches!(
                before,
                Phase::Idle | Phase::Current | Phase::Available | Phase::Ready
            ) {
                drop(state);
                return self.status();
            }
            state.phase = Phase::Checking;
            state.error = None;
            before
        };
        let found = self.look();
        // An installer from an earlier check or an earlier start of the app is used again.
        let ready = matches!(&found, Ok((_, Some(offer))) if self.is_downloaded(offer));
        if let Ok((_, offer)) = &found {
            self.clean(offer.as_ref().map(|o| o.file.as_str()));
        }
        {
            let mut state = self.state();
            match found {
                Ok((latest, offer)) => {
                    state.phase = match (&offer, ready) {
                        (None, _) => Phase::Current,
                        (Some(_), true) => Phase::Ready,
                        (Some(_), false) => Phase::Available,
                    };
                    state.latest = Some(latest);
                    state.received = 0;
                    state.offer = offer;
                }
                Err(e) => {
                    state.phase = before;
                    state.error = Some(e);
                }
            }
        }
        self.status()
    }

    /// The version of the latest release, and what to download when it is newer.
    fn look(&self) -> Result<(Version, Option<Offer>), String> {
        let release: Release = serde_json::from_str(&self.text(LATEST)?)
            .map_err(|_| "GitHub's answer about the latest release could not be read.")?;
        let tag = &release.tag_name;
        let version = tag
            .strip_prefix('v')
            .and_then(|v| Version::parse(v).ok())
            .ok_or_else(|| format!("The latest release has an unexpected version, {tag:?}."))?;
        // The flag on GitHub is set by hand, so a version that says it is a prerelease counts too.
        let prerelease = release.prerelease || !version.pre.is_empty();
        if release.draft || prerelease || !self.wants(&version) {
            return Ok((version, None));
        }
        let file = format!("MakingRest_{version}_x64-setup.exe");
        let asset = |name: &str| release.assets.iter().find(|a| a.name == name);
        let (Some(installer), Some(_)) = (asset(&file), asset(SUMS)) else {
            return Err(format!(
                "MakingRest {version} is out, but its installer or checksums are not. Try again later."
            ));
        };
        let sums = self.text(&format!("{DOWNLOADS}/{tag}/{SUMS}"))?;
        let sha256 = checksum(&sums, &file).ok_or_else(|| {
            format!("{SUMS} of MakingRest {version} does not list one checksum for {file}.")
        })?;
        let offer = Offer {
            version: version.clone(),
            size: installer.size,
            file,
            sha256,
        };
        Ok((version, Some(offer)))
    }

    fn text(&self, url: &str) -> Result<String, String> {
        let mut text = String::new();
        self.source
            .get(url)?
            .take(MAX_TEXT + 1)
            .read_to_string(&mut text)
            .map_err(|e| format!("Could not read GitHub's answer: {e}"))?;
        if text.len() as u64 > MAX_TEXT {
            return Err("GitHub's answer is too long to be right. Try again later.".into());
        }
        Ok(text)
    }

    /// Takes the download on, so a second one cannot start beside it. `download` then does it.
    pub fn begin_download(&self) -> Result<(), String> {
        let mut state = self.state();
        if state.phase != Phase::Available {
            return Err("There is no update to download. Check for updates first.".into());
        }
        state.phase = Phase::Downloading;
        state.received = 0;
        state.error = None;
        Ok(())
    }

    /// Downloads the installer and checks it. Runs until done, failed, or cancelled.
    pub fn download(&self) {
        let Some(offer) = self.state().offer.clone() else {
            return;
        };
        let part = self.dir.join(format!("{}.part", offer.file));
        let result = self.fetch(&offer, &part);
        if result.is_err() {
            let _ = fs::remove_file(&part);
        }
        let mut state = self.state();
        // A connection that broke while it was being cancelled was still cancelled.
        let cancelled = state.phase == Phase::Cancelling;
        state.phase = Phase::Available;
        match result {
            Ok(()) => state.phase = Phase::Ready,
            Err(Stop::Cancelled) => state.received = 0,
            Err(Stop::Failed(_)) if cancelled => state.received = 0,
            Err(Stop::Failed(e)) => {
                state.received = 0;
                state.error = Some(e);
            }
        }
    }

    fn fetch(&self, offer: &Offer, part: &Path) -> Result<(), Stop> {
        let not_saved = |e: std::io::Error| {
            Stop::Failed(format!(
                "Could not save the update in {}: {e}",
                self.dir.display()
            ))
        };
        fs::create_dir_all(&self.dir).map_err(not_saved)?;
        let url = format!("{DOWNLOADS}/v{}/{}", offer.version, offer.file);
        let mut body = self.source.get(&url).map_err(Stop::Failed)?;
        let mut file = create_alone(part).map_err(not_saved)?;
        let mut buf = vec![0u8; 256 * 1024];
        let mut received = 0u64;
        loop {
            if self.state().phase == Phase::Cancelling {
                return Err(Stop::Cancelled);
            }
            let n = match body.read(&mut buf) {
                Ok(n) => n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    return Err(Stop::Failed(format!(
                        "The download was interrupted: {e}. Try again."
                    )));
                }
            };
            if n == 0 {
                break;
            }
            received += n as u64;
            if received > offer.size {
                break;
            }
            file.write_all(&buf[..n]).map_err(not_saved)?;
            self.state().received = received;
        }
        if received < offer.size {
            return Err(Stop::Failed(format!(
                "The download was interrupted after {received} of {} bytes. Try again.",
                offer.size
            )));
        }
        file.sync_all().map_err(not_saved)?;
        drop(file);
        {
            let mut state = self.state();
            if state.phase == Phase::Cancelling {
                return Err(Stop::Cancelled);
            }
            state.phase = Phase::Verifying;
        }
        let (sha256, _) = sha256_file(part).map_err(not_saved)?;
        if received != offer.size || sha256 != offer.sha256 {
            return Err(Stop::Failed(
                "The download does not match its published checksum, so it was deleted. Try again."
                    .into(),
            ));
        }
        // Held to the end, so a cancel comes either before the installer is there or not at all.
        let state = self.state();
        if state.phase == Phase::Cancelling {
            return Err(Stop::Cancelled);
        }
        fs::rename(part, self.dir.join(&offer.file)).map_err(not_saved)
    }

    /// Asks a running download to stop. It deletes what it has so far.
    pub fn cancel(&self) -> UpdateStatus {
        {
            let mut state = self.state();
            if matches!(state.phase, Phase::Downloading | Phase::Verifying) {
                state.phase = Phase::Cancelling;
            }
        }
        self.status()
    }

    /// Starts the downloaded installer and waits until it runs. The app has to close when
    /// this works, and stays open when it does not.
    pub fn install(&self) -> Result<(), String> {
        let offer = {
            let mut state = self.state();
            match (state.phase, state.offer.clone()) {
                (Phase::Ready, Some(offer)) => {
                    state.phase = Phase::Installing;
                    state.error = None;
                    offer
                }
                _ => return Err("There is no downloaded update to install.".into()),
            }
        };
        let path = self.dir.join(&offer.file);
        // Kept open until the installer runs, so what was checked is what is started.
        let held = open_unchanging(&path);
        let (phase, error) = if held.is_ok() && self.is_downloaded(&offer) {
            match self.launch(&path) {
                Ok(()) => return Ok(()),
                Err(e) => (Phase::Ready, format!("The update was not installed. {e}")),
            }
        } else {
            drop(held);
            let _ = fs::remove_file(&path);
            (
                Phase::Available,
                "The downloaded installer is missing or was changed, so it was not started. Download it again.".into(),
            )
        };
        let mut state = self.state();
        state.phase = phase;
        state.received = 0;
        state.error = Some(error.clone());
        Err(error)
    }

    fn launch(&self, installer: &Path) -> Result<(), String> {
        let (log, old) = (self.dir.join(LOG), self.dir.join(OLD_LOG));
        // Moved away, so what is read there from now on is of this install.
        let moved = log.exists();
        if moved {
            fs::rename(&log, &old)
                .map_err(|_| "Another update is being installed. Wait until it is done.")?;
        }
        let result = (self.launch)(installer, &log);
        if result.is_err() && moved {
            // Nothing was replaced, so what the earlier install left still counts.
            let _ = fs::rename(&old, &log);
        }
        result
    }

    fn is_downloaded(&self, offer: &Offer) -> bool {
        let path = self.dir.join(&offer.file);
        fs::metadata(&path).is_ok_and(|m| m.is_file() && m.len() == offer.size)
            && sha256_file(&path).is_ok_and(|(sha256, _)| sha256 == offer.sha256)
    }

    /// Deletes what a closed app left half downloaded, and installers other than `keep`.
    /// Without one to keep, that is every installer there is no use for.
    pub fn clean(&self, keep: Option<&str>) {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let version = name
                .strip_prefix("MakingRest_")
                .and_then(|n| n.strip_suffix("_x64-setup.exe"))
                .and_then(|v| Version::parse(v).ok());
            let old = match (version, keep) {
                (Some(_), Some(keep)) => name != keep,
                (Some(version), None) => !self.wants(&version),
                (None, _) => name.starts_with("MakingRest_") && name.ends_with(".part"),
            };
            if old {
                // One in use, such as by another window's download, stays.
                let _ = fs::remove_file(entry.path());
            }
        }
    }
}

/// Starts the download in the background. `status` tells how it goes.
pub fn start_download(updater: &Arc<Updater>) -> Result<UpdateStatus, String> {
    updater.begin_download()?;
    let worker = updater.clone();
    std::thread::spawn(move || worker.download());
    Ok(updater.status())
}

/// Whether `a` comes after `b`. Build metadata does not count, as semver says.
fn is_newer(a: &Version, b: &Version) -> bool {
    a.cmp_precedence(b) == Ordering::Greater
}

/// The checksum of `file` in the lines of a `sha256sum` list. None when the list has
/// different ones for it.
fn checksum(sums: &str, file: &str) -> Option<String> {
    let mut found = sums
        .trim_start_matches('\u{feff}')
        .lines()
        .filter_map(|line| {
            let (hash, name) = line.trim().split_once(char::is_whitespace)?;
            let name = name.trim_start();
            let named = name.strip_prefix('*').unwrap_or(name) == file;
            let valid = hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit());
            (named && valid).then(|| hash.to_ascii_lowercase())
        });
    let first = found.next()?;
    found.all(|other| other == first).then_some(first)
}

/// What an install log says. See installer/hooks.nsh for its lines.
#[derive(Debug, PartialEq, Eq)]
struct InstallLog {
    version: Version,
    ok: bool,
    message: Option<String>,
    /// It stopped after files were taken away.
    incomplete: bool,
}

impl InstallLog {
    fn parse(text: &str) -> Option<Self> {
        let mut lines = text.lines();
        let version = Version::parse(lines.next()?.strip_prefix("installing ")?).ok()?;
        let lines: Vec<&str> = lines.filter(|l| !l.trim().is_empty()).collect();
        let last = lines.last().copied().unwrap_or_default();
        let ok = last == "done";
        let message = if ok {
            let warnings: Vec<&str> = lines
                .iter()
                .filter_map(|l| l.strip_prefix("warning: "))
                .collect();
            (!warnings.is_empty()).then(|| warnings.join(" "))
        } else {
            Some(match last.strip_prefix("error: ") {
                Some(why) => why.to_string(),
                None => "The installer was stopped before it was done. Install the update again."
                    .to_string(),
            })
        };
        let incomplete = !ok
            && lines
                .iter()
                .any(|l| *l == "Removing the older payload" || *l == "Writing the new files");
        Some(Self {
            version,
            ok,
            message,
            incomplete,
        })
    }
}

/// The installer writes UTF-16 with a byte order mark.
fn read_log(path: &Path) -> std::io::Result<String> {
    let bytes = fs::read(path)?;
    Ok(match bytes.strip_prefix(&[0xff, 0xfe]) {
        Some(text) => {
            let units: Vec<u16> = text
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_le_bytes(*c))
                .collect();
            String::from_utf16_lossy(&units)
        }
        None => String::from_utf8_lossy(&bytes).into_owned(),
    })
}

/// Whether the installer still has its log open. It lets others read it, but not write.
fn is_written(log: &Path) -> bool {
    OpenOptions::new().append(true).open(log).is_err()
}

/// `%LOCALAPPDATA%\MakingRest\cache\updates`, beside the payload cache.
fn update_dir() -> PathBuf {
    if let Some(cache) = std::env::var_os("MAKINGREST_CACHE_DIR") {
        return PathBuf::from(cache).join("updates");
    }
    makingrest_payload::fetch::default_cache_root().with_file_name("updates")
}

/// Creates a file that no other process can write or delete while it is open.
fn create_alone(path: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    share_reads_only(&mut options);
    options.open(path)
}

/// Opens a file that no other process can write or delete while it is open.
fn open_unchanging(path: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    share_reads_only(&mut options);
    options.open(path)
}

#[cfg(windows)]
fn share_reads_only(options: &mut OpenOptions) {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_SHARE_READ: u32 = 1;
    options.share_mode(FILE_SHARE_READ);
}

#[cfg(not(windows))]
fn share_reads_only(_options: &mut OpenOptions) {}

/// What the installer is started with: without any window (`/S`), as an update (`/UPDATE`),
/// and MakingRest opens again at the end (`/R`). `launch` adds the log.
#[cfg_attr(not(windows), allow(dead_code))]
const INSTALLER_ARGS: [&str; 3] = ["/S", "/UPDATE", "/R"];

/// An installer checks itself before it does anything, which takes seconds, and longer when a
/// virus scanner reads it first.
#[cfg_attr(not(windows), allow(dead_code))]
const START_LIMIT: Duration = Duration::from_secs(300);

#[cfg(windows)]
fn launch(installer: &Path, log: &Path) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    let mut child = std::process::Command::new(installer)
        .args(INSTALLER_ARGS)
        // Quoted the way NSIS reads it: only the value.
        .raw_arg(format!("/LOG=\"{}\"", log.display()))
        .spawn()
        .map_err(|e| format!("The installer {} did not start: {e}", installer.display()))?;
    let began = std::time::Instant::now();
    loop {
        // Asked before the log is read, so a last line is not missed.
        let ended = child.try_wait().map_err(|e| e.to_string())?;
        let text = read_log(log).unwrap_or_default();
        if let Some((first, _)) = text.split_once('\n') {
            return match first.trim_end().strip_prefix("error: ") {
                Some(why) => Err(why.to_string()),
                None => Ok(()),
            };
        }
        if let Some(status) = ended {
            return Err(format!(
                "The installer stopped before it began ({status}). Download it again if this goes on."
            ));
        }
        if began.elapsed() > START_LIMIT {
            let _ = child.kill();
            return Err("The installer did not begin within 5 minutes, so it was stopped.".into());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}
#[cfg(not(windows))]
fn launch(_installer: &Path, _log: &Path) -> Result<(), String> {
    Err("The installer is for Windows.".into())
}

struct GitHub;

impl Source for GitHub {
    fn get(&self, url: &str) -> Result<Box<dyn Read + Send>, String> {
        // No limit on the whole request: the installer is large. A stalled one ends by itself.
        let agent = ureq::AgentBuilder::new()
            .https_only(true)
            .timeout_connect(Duration::from_secs(20))
            .timeout_read(Duration::from_secs(30))
            .user_agent("MakingRest")
            .build();
        match agent.get(url).call() {
            Ok(response) => Ok(response.into_reader()),
            Err(ureq::Error::Status(403 | 429, _)) => {
                Err("GitHub is limiting requests from this network. Try again in an hour.".into())
            }
            Err(ureq::Error::Status(404, _)) => {
                Err("GitHub has no such release file. Try again later.".into())
            }
            Err(ureq::Error::Status(code, _)) => {
                Err(format!("GitHub answered {code}. Try again later."))
            }
            Err(ureq::Error::Transport(t)) => Err(format!(
                "Could not reach GitHub: {}. Check the internet connection and try again.",
                t.message().unwrap_or("connection failed")
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::io::Cursor;

    const BODY: &[u8] = b"a new installer";
    const FILE: &str = "MakingRest_2.1.0_x64-setup.exe";

    type Answer = Box<dyn Fn() -> Result<Box<dyn Read + Send>, String> + Send + Sync>;

    #[derive(Clone, Default)]
    struct Fake {
        answers: Arc<Mutex<HashMap<String, Answer>>>,
        asked: Arc<Mutex<Vec<String>>>,
    }

    impl Fake {
        fn answer(&self, url: &str, bytes: impl AsRef<[u8]>) {
            let bytes = bytes.as_ref().to_vec();
            self.reader(url, move || Box::new(Cursor::new(bytes.clone())));
        }
        fn reader(
            &self,
            url: &str,
            make: impl Fn() -> Box<dyn Read + Send> + Send + Sync + 'static,
        ) {
            let answer: Answer = Box::new(move || Ok(make()));
            self.answers.lock().unwrap().insert(url.into(), answer);
        }
        fn asked(&self) -> Vec<String> {
            self.asked.lock().unwrap().clone()
        }
    }

    impl Source for Fake {
        fn get(&self, url: &str) -> Result<Box<dyn Read + Send>, String> {
            self.asked.lock().unwrap().push(url.into());
            match self.answers.lock().unwrap().get(url) {
                Some(answer) => answer(),
                None => Err("offline".into()),
            }
        }
    }

    struct Setup {
        dir: tempfile::TempDir,
        net: Fake,
        launched: Arc<Mutex<Vec<PathBuf>>>,
        updater: Arc<Updater>,
    }

    fn sha(bytes: &[u8]) -> String {
        let file = tempfile::NamedTempFile::new().unwrap();
        fs::write(file.path(), bytes).unwrap();
        sha256_file(file.path()).unwrap().0
    }

    fn release(tag: &str, assets: &[(&str, usize)]) -> String {
        let assets: Vec<_> = assets
            .iter()
            .map(|(name, size)| serde_json::json!({ "name": name, "size": size }))
            .collect();
        serde_json::json!({ "tag_name": tag, "assets": assets }).to_string()
    }

    fn url(file: &str) -> String {
        format!("{DOWNLOADS}/v2.1.0/{file}")
    }

    /// An app at 2.0.4 with release 2.1.0 out.
    fn setup() -> Setup {
        let dir = tempfile::tempdir().unwrap();
        let net = Fake::default();
        net.answer(
            LATEST,
            release("v2.1.0", &[(FILE, BODY.len()), (SUMS, 100)]),
        );
        net.answer(&url(SUMS), format!("{}  {FILE}\n", sha(BODY)));
        net.answer(&url(FILE), BODY);
        let launched = Arc::new(Mutex::new(Vec::new()));
        let seen = launched.clone();
        let updater = Updater::with(
            dir.path().join("updates"),
            Version::new(2, 0, 4),
            Box::new(net.clone()),
            Box::new(move |path, _| {
                seen.lock().unwrap().push(path.to_path_buf());
                Ok(())
            }),
        );
        Setup {
            dir,
            net,
            launched,
            updater: Arc::new(updater),
        }
    }

    impl Setup {
        fn files(&self) -> Vec<String> {
            let Ok(entries) = fs::read_dir(self.dir.path().join("updates")) else {
                return Vec::new();
            };
            entries
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect()
        }
        fn path(&self, name: &str) -> PathBuf {
            self.dir.path().join("updates").join(name)
        }
        fn download(&self) -> UpdateStatus {
            self.updater.begin_download().unwrap();
            self.updater.download();
            self.updater.status()
        }
    }

    #[test]
    fn a_newer_release_is_downloaded_checked_and_started() {
        let s = setup();
        let found = s.updater.check();
        assert_eq!(found.phase, Phase::Available, "{:?}", found.error);
        assert_eq!(found.latest.as_deref(), Some("2.1.0"));
        assert_eq!(found.size, BODY.len() as u64);
        assert!(s.updater.install().is_err(), "nothing is downloaded yet");

        let done = s.download();
        assert_eq!(done.phase, Phase::Ready, "{:?}", done.error);
        assert_eq!(done.received, BODY.len() as u64);
        assert_eq!(s.files(), [FILE]);
        assert!(s.launched.lock().unwrap().is_empty(), "only when asked");

        s.updater.install().unwrap();
        assert_eq!(*s.launched.lock().unwrap(), [s.path(FILE)]);
        assert_eq!(s.updater.status().phase, Phase::Installing);
        assert!(s.updater.install().is_err(), "it is started once");
        assert_eq!(INSTALLER_ARGS, ["/S", "/UPDATE", "/R"], "no window");
    }

    #[test]
    fn the_same_and_older_releases_are_not_offered() {
        for tag in [
            "v2.0.4",
            "v2.0.4+build.9",
            "v2.0.4-rc.1",
            "v2.0.3",
            "v1.12.0",
        ] {
            let s = setup();
            s.net.answer(LATEST, release(tag, &[(FILE, 1), (SUMS, 1)]));
            let found = s.updater.check();
            assert_eq!(found.phase, Phase::Current, "{tag}");
            assert_eq!(found.error, None);
            assert!(s.updater.begin_download().is_err());
            assert_eq!(s.net.asked(), [LATEST], "nothing else is asked for");
        }
    }

    /// GitHub's own flag is set by hand, so the version has to say it too.
    #[test]
    fn a_prerelease_is_not_offered_even_without_its_flag() {
        for tag in ["v2.1.0-rc.1", "v3.0.0-beta"] {
            let s = setup();
            let file = format!("MakingRest_{}_x64-setup.exe", &tag[1..]);
            s.net.answer(LATEST, release(tag, &[(&file, 1), (SUMS, 1)]));
            s.net.answer(
                &format!("{DOWNLOADS}/{tag}/{SUMS}"),
                format!("{}  {file}\n", sha(BODY)),
            );
            let found = s.updater.check();
            assert_eq!(found.phase, Phase::Current, "{tag}");
            assert_eq!(s.net.asked(), [LATEST]);
        }
    }

    #[test]
    fn an_answer_that_is_too_long_is_an_error() {
        let s = setup();
        let mut sums = format!("{}  {FILE}\n", sha(BODY));
        sums.push_str(&"#".repeat(MAX_TEXT as usize));
        s.net.answer(&url(SUMS), sums);
        let found = s.updater.check();
        assert_eq!(found.phase, Phase::Idle);
        assert!(found.error.unwrap().contains("too long"));
    }

    /// The app, the CLI, the helper and the whole payload are one installer. The DMA helper's
    /// installer is in the same release, and must never be taken for it.
    #[test]
    fn the_update_is_the_installer_of_the_whole_package() {
        let s = setup();
        let helper = "MakingRest_DMA_Helper_2.1.0_x64-setup.exe";
        s.net.answer(
            LATEST,
            release("v2.1.0", &[(helper, 5), (SUMS, 100), (FILE, BODY.len())]),
        );
        s.net.answer(
            &url(SUMS),
            format!("{}  {helper}\n{}  {FILE}\n", sha(b"other"), sha(BODY)),
        );
        s.updater.check();
        assert_eq!(s.download().phase, Phase::Ready);
        s.updater.install().unwrap();
        assert_eq!(*s.launched.lock().unwrap(), [s.path(FILE)]);
        assert_eq!(s.net.asked(), [LATEST.to_string(), url(SUMS), url(FILE)]);

        let config: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.installer.conf.json")).unwrap();
        let resources = config["bundle"]["resources"].as_object().unwrap();
        for (from, to) in [
            ("makingrest.exe", "bin/makingrest.exe"),
            ("makingrest-helper.exe", "bin/makingrest-helper.exe"),
            ("payload", "payload"),
        ] {
            assert_eq!(
                resources[&format!("../../target/installer-stage/{from}")],
                to
            );
        }
    }

    /// Starts a stand-in for the installer the way the real one is started.
    #[cfg(windows)]
    #[test]
    fn the_installer_is_started_silently_and_waited_for_until_it_begins() {
        let dir = tempfile::tempdir().unwrap();
        let setup = dir.path().join("a setup.bat");
        let log = dir.path().join("the log");
        let run = |line: &str| {
            let _ = fs::remove_file(&log);
            let text = format!("@echo %*>\"%~dp0args\"\r\n{line}\r\n");
            fs::write(&setup, text).unwrap();
            launch(&setup, &log)
        };
        run("@echo installing 2.1.0>\"%~dp0the log\"").unwrap();
        let args = fs::read_to_string(dir.path().join("args")).unwrap();
        assert_eq!(
            args.trim().replace("\"/", "/").replace("\" ", " "),
            format!("/S /UPDATE /R /LOG=\"{}\"", log.display())
        );
        let full = run("@echo error: The disk is full.>\"%~dp0the log\"");
        assert_eq!(full.unwrap_err(), "The disk is full.");
        assert!(run("@exit 2").unwrap_err().contains("exit code: 2"));
        assert!(launch(&dir.path().join("missing.exe"), &log).is_err());
    }

    /// An app that opens at `version` after an install that left `log`.
    fn reopened(version: &str, log: &str) -> Setup {
        let mut s = setup();
        Arc::get_mut(&mut s.updater).unwrap().current = Version::parse(version).unwrap();
        fs::create_dir_all(s.path("")).unwrap();
        let mut bytes = vec![0xff, 0xfe];
        bytes.extend(log.encode_utf16().flat_map(u16::to_le_bytes));
        fs::write(s.path(LOG), bytes).unwrap();
        s
    }

    #[test]
    fn the_app_that_opens_after_an_update_tells_how_it_went() {
        let s = reopened(
            "2.1.0",
            "installing 2.1.0\r\nWriting the new files\r\ndone\r\n",
        );
        assert!(!s.updater.settle());
        let last = s.updater.status().last.unwrap();
        assert!(last.ok);
        assert_eq!((last.version.as_str(), last.message), ("2.1.0", None));
        assert_eq!(s.files(), [OLD_LOG], "it is told once, and kept to look at");
        assert_eq!(s.updater.check().phase, Phase::Current);

        let s = reopened(
            "2.1.0",
            "installing 2.1.0\r\npath.ps1: no\r\nwarning: No PATH.\r\ndone\r\n",
        );
        s.updater.settle();
        let last = s.updater.status().last.unwrap();
        assert!(last.ok);
        assert_eq!(last.message.as_deref(), Some("No PATH."));
    }

    #[test]
    fn an_update_that_failed_before_it_took_anything_away_is_told_once() {
        let s = reopened("2.0.4", "installing 2.1.0\r\nerror: Jos\u{e9} is open.\r\n");
        s.updater.settle();
        let last = s.updater.status().last.unwrap();
        assert!(!last.ok);
        assert_eq!(last.message.as_deref(), Some("Jos\u{e9} is open."));
        assert_eq!(last.log, s.path(OLD_LOG).display().to_string());
        assert_eq!(s.files(), [OLD_LOG]);
        assert_eq!(s.updater.check().phase, Phase::Available);
    }

    /// The new app can be there while its payload is not. Its version alone would say that
    /// there is nothing to install.
    #[test]
    fn a_half_installed_version_is_offered_again_until_an_install_works() {
        let s = reopened("2.1.0", "installing 2.1.0\r\nWriting the new files\r\n");
        fs::write(s.path(FILE), BODY).unwrap();
        s.updater.settle();
        let last = s.updater.status().last.unwrap();
        assert!(last.message.unwrap().contains("stopped before it was done"));
        s.updater.clean(None);
        assert!(s.path(FILE).exists(), "its installer is still of use");
        assert!(s.path(LOG).exists(), "the next start has to know it too");
        assert_eq!(s.updater.check().phase, Phase::Ready);
        s.updater.install().unwrap();
        assert_eq!(*s.launched.lock().unwrap(), [s.path(FILE)]);
        assert!(!s.path(LOG).exists(), "the new install writes its own");
    }

    #[test]
    fn an_installer_that_does_not_begin_does_not_hide_an_incomplete_install() {
        let mut s = reopened("2.1.0", "installing 2.1.0\r\nWriting the new files\r\n");
        Arc::get_mut(&mut s.updater).unwrap().launch = Box::new(|_, _| Err("blocked".into()));
        s.updater.settle();
        s.updater.check();
        s.download();
        assert!(s.updater.install().is_err());
        assert!(s.path(LOG).exists());
    }

    #[test]
    fn logs_that_say_nothing_about_this_app_are_put_away() {
        for log in [
            "",
            "error: The disk is full.\r\n",
            "installing 9.0.0\r\ndone\r\n",
        ] {
            let s = reopened("2.0.4", log);
            assert!(!s.updater.settle());
            assert_eq!(s.updater.status().last, None, "{log}");
            assert_eq!(s.files(), [OLD_LOG]);
        }
        let s = setup();
        assert!(!s.updater.settle(), "no log at all");
        assert_eq!(s.updater.status().last, None);
    }

    #[cfg(windows)]
    #[test]
    fn an_app_opened_during_an_install_waits_for_it() {
        use std::os::windows::fs::OpenOptionsExt;
        let s = reopened("2.1.0", "installing 2.1.0\r\n");
        let mut options = OpenOptions::new();
        let mut open = options
            .append(true)
            .share_mode(1)
            .open(s.path(LOG))
            .unwrap();
        assert!(s.updater.settle());
        let status = s.updater.status();
        assert_eq!(status.phase, Phase::Installing);
        assert_eq!(status.latest.as_deref(), Some("2.1.0"));
        assert_eq!(s.updater.check().phase, Phase::Installing);
        let done: Vec<u8> = "done\r\n"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        open.write_all(&done).unwrap();
        drop(open);
        assert!(!s.updater.settle());
        let status = s.updater.status();
        assert_eq!(status.phase, Phase::Idle);
        assert!(status.last.unwrap().ok);
    }
    #[test]
    fn versions_are_compared_by_number() {
        let v = |text: &str| Version::parse(text).unwrap();
        assert!(is_newer(&v("2.0.10"), &v("2.0.9")));
        assert!(is_newer(&v("2.10.0"), &v("2.9.9")));
        assert!(is_newer(&v("2.1.0"), &v("2.1.0-rc.2")));
        assert!(!is_newer(&v("2.1.0-rc.2"), &v("2.1.0")));
    }

    #[test]
    fn a_malformed_release_is_an_error() {
        let bodies = [
            release("2.1.0", &[]),
            release("v2.1", &[]),
            release("v2.01.0", &[]),
            release("v../../x", &[]),
            release("latest", &[]),
            "<html>".into(),
            "{}".into(),
        ];
        for body in bodies {
            let s = setup();
            s.net.answer(LATEST, &body);
            let found = s.updater.check();
            assert_eq!(found.phase, Phase::Idle, "{body}");
            assert!(found.error.is_some(), "{body}");
        }
    }

    #[test]
    fn a_release_without_its_installer_or_checksum_is_not_offered() {
        let s = setup();
        s.net.answer(LATEST, release("v2.1.0", &[(SUMS, 1)]));
        assert!(s.updater.check().error.unwrap().contains("Try again later"));

        let s = setup();
        s.net.answer(LATEST, release("v2.1.0", &[(FILE, 1)]));
        assert_eq!(s.updater.check().phase, Phase::Idle);

        let s = setup();
        s.net
            .answer(&url(SUMS), format!("{}  Other.exe\n", sha(BODY)));
        assert!(s.updater.check().error.unwrap().contains("does not list"));
    }

    #[test]
    fn the_checksum_is_the_one_of_the_exact_file() {
        let (a, b) = ("a".repeat(64), "B".repeat(64));
        let sums =
            format!("\u{feff}{a}  MakingRest_DMA_Helper_2.1.0_x64-setup.exe\r\n{b} *{FILE}\r\n");
        assert_eq!(checksum(&sums, FILE), Some("b".repeat(64)));
        assert_eq!(checksum(&format!("abc  {FILE}"), FILE), None);
        assert_eq!(checksum(&format!("{}  {FILE}", "z".repeat(64)), FILE), None);
        assert_eq!(checksum("", FILE), None);
        let twice = format!("{a}  {FILE}\n{a}  {FILE}\n");
        assert_eq!(checksum(&twice, FILE), Some(a.clone()));
        let conflict = format!("{a}  {FILE}\n{b}  {FILE}\n");
        assert_eq!(checksum(&conflict, FILE), None, "which one is right?");
    }

    #[test]
    fn a_download_with_the_wrong_content_is_deleted() {
        let s = setup();
        s.updater.check();
        // The same length, a longer one, and a shorter one.
        for (body, why) in [
            (&b"a bad installer"[..], "checksum"),
            (&b"a new installer and more"[..], "checksum"),
            (&b"a new"[..], "interrupted"),
        ] {
            s.net.answer(&url(FILE), body);
            let status = s.download();
            assert_eq!(status.phase, Phase::Available);
            assert!(status.error.unwrap().contains(why));
            assert!(s.files().is_empty());
            assert!(s.updater.install().is_err());
        }
        s.net.answer(&url(FILE), BODY);
        assert_eq!(s.download().phase, Phase::Ready, "trying again works");
    }

    /// Gives some bytes, then runs `then`.
    struct Partly<F>(bool, F);
    impl<F: FnMut() -> std::io::Result<usize>> Read for Partly<F> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if std::mem::replace(&mut self.0, true) {
                return (self.1)();
            }
            buf[..5].copy_from_slice(&BODY[..5]);
            Ok(5)
        }
    }

    #[test]
    fn a_broken_connection_leaves_no_file() {
        let s = setup();
        s.updater.check();
        s.net.reader(&url(FILE), || {
            Box::new(Partly(false, || {
                Err(std::io::Error::other("connection reset"))
            }))
        });
        let status = s.download();
        assert_eq!(status.phase, Phase::Available);
        assert!(status.error.unwrap().contains("connection reset"));
        assert!(s.files().is_empty());
    }

    #[test]
    fn a_cancelled_download_leaves_no_file() {
        let s = setup();
        s.updater.check();
        assert_eq!(
            s.updater.cancel().phase,
            Phase::Available,
            "nothing to cancel"
        );
        let updater = s.updater.clone();
        let part = s.path(&format!("{FILE}.part"));
        s.net.reader(&url(FILE), move || {
            let (updater, part) = (updater.clone(), part.clone());
            Box::new(Partly(false, move || {
                assert!(part.exists());
                assert_eq!(updater.status().received, 5);
                assert_eq!(updater.cancel().phase, Phase::Cancelling);
                Ok(0)
            }))
        });
        s.updater.begin_download().unwrap();
        assert!(s.updater.begin_download().is_err(), "one at a time");
        assert_eq!(s.updater.check().phase, Phase::Downloading);
        s.updater.download();
        let status = s.updater.status();
        // The body ended short too, but the cancel is what the person did.
        assert_eq!(status.phase, Phase::Available);
        assert_eq!(status.error, None);
        assert!(s.files().is_empty());
    }

    #[test]
    fn an_installer_changed_after_the_download_is_not_started() {
        let s = setup();
        s.updater.check();
        s.download();
        fs::write(s.path(FILE), b"a bad installer").unwrap();
        assert!(s.updater.install().unwrap_err().contains("changed"));
        assert!(s.launched.lock().unwrap().is_empty());
        assert_eq!(s.updater.status().phase, Phase::Available);
        assert!(s.files().is_empty());
    }

    #[test]
    fn an_installer_that_does_not_start_can_be_tried_again() {
        let mut s = setup();
        Arc::get_mut(&mut s.updater).unwrap().launch = Box::new(|_, _| Err("blocked".into()));
        s.updater.check();
        s.download();
        assert!(s.updater.install().unwrap_err().contains("blocked"));
        let status = s.updater.status();
        assert_eq!(status.phase, Phase::Ready);
        assert!(status.error.unwrap().contains("blocked"));
        assert_eq!(s.files(), [FILE]);
    }

    #[test]
    fn a_check_uses_a_good_download_again_and_clears_the_rest() {
        let s = setup();
        fs::create_dir_all(s.path("")).unwrap();
        let old = "MakingRest_2.0.4_x64-setup.exe";
        for name in [old, "MakingRest_2.1.0_x64-setup.exe.part", "notes.txt"] {
            fs::write(s.path(name), b"x").unwrap();
        }
        fs::write(s.path(FILE), BODY).unwrap();
        s.updater.clean(None);
        let mut left = s.files();
        left.sort();
        assert_eq!(
            left,
            [FILE, "notes.txt"],
            "a newer installer is kept at the start"
        );
        assert_eq!(s.updater.check().phase, Phase::Ready);

        fs::write(s.path(FILE), b"half").unwrap();
        assert_eq!(s.updater.check().phase, Phase::Available);
    }

    #[test]
    fn a_failed_check_keeps_what_was_found_before() {
        let s = setup();
        s.updater.check();
        s.net.answers.lock().unwrap().clear();
        let status = s.updater.check();
        assert_eq!(status.phase, Phase::Available);
        assert_eq!(status.error.as_deref(), Some("offline"));
    }

    #[cfg(windows)]
    #[test]
    fn a_file_held_for_the_installer_cannot_be_changed_but_can_be_run() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("setup.exe");
        let system = std::env::var_os("SystemRoot").unwrap();
        fs::copy(Path::new(&system).join("System32/where.exe"), &path).unwrap();
        let held = open_unchanging(&path).unwrap();
        assert!(fs::write(&path, b"x").is_err());
        assert!(fs::remove_file(&path).is_err());
        assert!(sha256_file(&path).is_ok());
        let ran = std::process::Command::new(&path)
            .arg("/?")
            .output()
            .expect("it starts while it is held");
        assert!(ran.status.success());
        drop(held);
    }
}
