//! The agent's LAN listener. TLS only, private LAN binds, pairing, approval gate, and the
//! request loop over the existing `Desktop` trait.

use crate::approval::ApprovalState;
use crate::crypto::TlsIdentity;
use crate::framing::{self, FrameError, KIND_HELLO, KIND_REQUEST, KIND_RESPONSE};
use crate::log::AuditLog;
use crate::pairing::PairingState;
use crate::pin_store::{self, AgentPairing};
use crate::protocol::*;
use crate::transport;
use base64::Engine;
use makingrest_control::{CaptureTarget, Desktop};
use makingrest_perception::Frame;
use makingrest_wbcore::{TypedFailure, WbResult};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// How the listener binds. Normal operation uses `Lan` (private addresses only, loopback
/// refused); `Loopback` is the explicit test switch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BindMode {
    Lan,
    Loopback,
}

#[derive(Debug, Clone)]
pub struct AgentServerConfig {
    pub bind: BindMode,
    pub port: u16,
    /// Automatically press the agent-side Confirm after checking the code. Used for
    /// headless installs/`--yes`; the normal installer UI calls `PairingState::confirm_agent`.
    pub auto_confirm: bool,
    pub staging_root: PathBuf,
    pub pairing_path: PathBuf,
    pub log_path: PathBuf,
    pub agent_version: String,
    pub identity: TlsIdentity,
    pub pair_timeout_ms: u64,
}

impl AgentServerConfig {
    /// Defaults under `%LOCALAPPDATA%\MakingRest\Agent`.
    pub fn new(identity: TlsIdentity) -> Self {
        let dir = pin_store::agent_dir();
        Self {
            bind: BindMode::Lan,
            port: DEFAULT_PORT,
            auto_confirm: false,
            staging_root: dir.join("staging"),
            pairing_path: dir.join("pairing.json"),
            log_path: dir.join("agent.log"),
            agent_version: env!("CARGO_PKG_VERSION").to_string(),
            identity,
            pair_timeout_ms: crate::pairing::PAIR_TIMEOUT_MS,
        }
    }
}

#[derive(Clone)]
struct PendingFile {
    size: u64,
    sha256: String,
}

struct Staging {
    root: PathBuf,
    pending: HashMap<String, PendingFile>,
}

impl Staging {
    fn new(root: PathBuf) -> Self {
        let _ = std::fs::create_dir_all(&root);
        Self {
            root,
            pending: HashMap::new(),
        }
    }

    fn safe_rel(&self, rel: &str) -> WbResult<PathBuf> {
        let path = Path::new(rel);
        if rel.is_empty()
            || path.is_absolute()
            || path.components().any(|c| {
                matches!(
                    c,
                    Component::ParentDir | Component::RootDir | Component::Prefix(_)
                )
            })
            || path
                .components()
                .any(|c| !matches!(c, Component::Normal(_)))
        {
            return Err(TypedFailure::new(
                "BadStagingPath",
                format!("staging path `{rel}` must be a relative path inside the staging folder"),
                "pass a relative path such as run-1\\cheat.exe",
            ));
        }
        Ok(self.root.join(path))
    }

    fn begin(&mut self, files: &[StageSpec]) -> WbResult<Value> {
        self.pending.clear();
        for spec in files {
            let abs = self.safe_rel(&spec.path)?;
            let _ = std::fs::remove_file(part_path(&abs));
            if let Some(parent) = abs.parent() {
                std::fs::create_dir_all(parent).map_err(|e| {
                    TypedFailure::new(
                        "StagingWriteFailed",
                        format!("could not create {}: {e}", parent.display()),
                        "check that the agent's install folder is writable",
                    )
                })?;
            }
            self.pending.insert(
                spec.path.clone(),
                PendingFile {
                    size: spec.size,
                    sha256: spec.sha256.to_ascii_lowercase(),
                },
            );
        }
        Ok(json!({"files": files.len()}))
    }

    fn chunk(&mut self, rel: &str, offset: u64, data_b64: &str) -> WbResult<Value> {
        let abs = self.safe_rel(rel)?;
        let Some(spec) = self.pending.get(rel) else {
            return Err(TypedFailure::new(
                "StageNotStarted",
                format!("no StageBegin declared `{rel}`"),
                "send StageBegin before StageChunk",
            ));
        };
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(data_b64)
            .map_err(|e| {
                TypedFailure::new(
                    "BadStagingData",
                    format!("chunk data is not valid base64: {e}"),
                    "re-send the chunk from the harness",
                )
            })?;
        if offset + bytes.len() as u64 > spec.size {
            return Err(TypedFailure::new(
                "StagingTooLarge",
                format!(
                    "chunk at offset {offset} of {} bytes exceeds declared size {}",
                    bytes.len(),
                    spec.size
                ),
                "declare the right size in StageBegin",
            ));
        }
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(part_path(&abs))
            .map_err(|e| {
                TypedFailure::new(
                    "StagingWriteFailed",
                    format!("could not open {}: {e}", part_path(&abs).display()),
                    "check that the agent's staging folder is writable",
                )
            })?;
        file.seek(SeekFrom::Start(offset)).map_err(|e| {
            TypedFailure::new("StagingWriteFailed", e.to_string(), "re-send the stage")
        })?;
        file.write_all(&bytes).map_err(|e| {
            TypedFailure::new("StagingWriteFailed", e.to_string(), "re-send the stage")
        })?;
        Ok(json!({"written": bytes.len()}))
    }

    fn commit(&mut self, rel: &str) -> WbResult<Value> {
        let abs = self.safe_rel(rel)?;
        let Some(spec) = self.pending.get(rel).cloned() else {
            return Err(TypedFailure::new(
                "StageNotStarted",
                format!("no StageBegin declared `{rel}`"),
                "send StageBegin before StageCommit",
            ));
        };
        let part = part_path(&abs);
        let bytes = std::fs::read(&part).map_err(|e| {
            TypedFailure::new(
                "StagingIncomplete",
                format!("could not read staged file {rel}: {e}"),
                "send every chunk before StageCommit",
            )
        })?;
        if bytes.len() as u64 != spec.size {
            return Err(TypedFailure::new(
                "StagingSizeMismatch",
                format!("{rel}: expected {} bytes, got {}", spec.size, bytes.len()),
                "re-stage the file",
            ));
        }
        use sha2::{Digest, Sha256};
        let mut hasher = Sha256::new();
        hasher.update(&bytes);
        let actual = crate::crypto::hex(&hasher.finalize());
        if actual != spec.sha256 {
            return Err(TypedFailure::new(
                "StagingHashMismatch",
                format!("{rel}: expected sha256 {}, got {actual}", spec.sha256),
                "re-stage the file; the copy was corrupted",
            ));
        }
        std::fs::rename(&part, &abs).map_err(|e| {
            TypedFailure::new(
                "StagingCommitFailed",
                format!("could not move {rel} into place: {e}"),
                "make sure the file is not locked",
            )
        })?;
        self.pending.remove(rel);
        Ok(json!({"path": rel, "bytes": spec.size}))
    }

    fn launch(&self, rel: &str, args: &[String], workdir: Option<&str>) -> WbResult<u32> {
        let exe = self.safe_rel(rel)?;
        if !exe.is_file() {
            return Err(TypedFailure::new(
                "StagedFileMissing",
                format!("staged executable `{rel}` was not found"),
                "stage and commit the file before Launch",
            ));
        }
        let cwd = match workdir {
            Some(dir) => self.safe_rel(dir)?,
            None => self.root.clone(),
        };
        // A staged file arrives without the execute bit that Unix needs.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).map_err(
                |e| {
                    TypedFailure::new(
                        "LaunchFailed",
                        format!("could not make `{rel}` executable: {e}"),
                        "check the staging folder is writable",
                    )
                },
            )?;
        }
        let child = std::process::Command::new(&exe)
            .args(args)
            .current_dir(&cwd)
            .spawn()
            .map_err(|e| {
                TypedFailure::new(
                    "LaunchFailed",
                    format!("could not start `{rel}`: {e}"),
                    "check the executable matches the game machine's architecture and its DLLs were staged",
                )
            })?;
        Ok(child.id())
    }
}

/// The installed program and/or game folder one connection declared with `SetTarget`,
/// both resolved on this machine (links followed, real casing).
#[derive(Debug, Clone, PartialEq, Eq)]
struct InstalledTarget {
    exe: Option<PathBuf>,
    dir: Option<PathBuf>,
}

impl InstalledTarget {
    fn declare(exe: Option<&str>, dir: Option<&str>) -> WbResult<Self> {
        if exe.is_none() && dir.is_none() {
            return Err(TypedFailure::new(
                "BadTargetPath",
                "SetTarget named neither a program nor a game folder",
                "pass the installed program's path, its game folder, or both",
            ));
        }
        let exe = exe
            .map(|e| {
                let path = resolve_local(e, "the target program")?;
                require_program(&path, e)?;
                Ok::<_, TypedFailure>(path)
            })
            .transpose()?;
        let dir = dir
            .map(|d| {
                let path = resolve_local(d, "the game folder")?;
                if !path.is_dir() {
                    return Err(TypedFailure::new(
                        "BadTargetPath",
                        format!("the game folder `{d}` is not a folder"),
                        "pass the folder the game is installed in",
                    ));
                }
                refuse_broad_folder(&path, d)?;
                Ok(path)
            })
            .transpose()?;
        Ok(Self { exe, dir })
    }

    /// The resolved program `path` names when it is the declared program or a program
    /// inside the declared folder.
    fn check(&self, path: &str) -> WbResult<PathBuf> {
        let resolved = resolve_local(path, "the program")?;
        require_program(&resolved, path)?;
        let is_exe = self.exe.as_ref().is_some_and(|e| *e == resolved);
        let in_dir = self
            .dir
            .as_ref()
            .is_some_and(|d| resolved != *d && resolved.starts_with(d));
        if !is_exe && !in_dir {
            return Err(TypedFailure::new(
                "OutsideTarget",
                format!(
                    "`{path}` is neither the session's target program nor inside its game folder"
                ),
                "start only the configured game program, or a program in the configured game folder",
            ));
        }
        Ok(resolved)
    }

    fn launch(&self, path: &str, args: &[String]) -> WbResult<(u32, PathBuf)> {
        let exe = self.check(path)?;
        let run = plain_path(&exe);
        let cwd = run
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| run.clone());
        let child = std::process::Command::new(&run)
            .args(args)
            .current_dir(&cwd)
            .spawn()
            .map_err(|e| {
                TypedFailure::new(
                    "LaunchFailed",
                    format!("could not start `{}`: {e}", run.display()),
                    "check the installed program still starts on the game machine",
                )
            })?;
        Ok((child.id(), run))
    }

    /// The resolved game file `path` names, when it may be read: an .exe, .dll, or .dat
    /// inside the declared folder, which must hold the declared program too. The folder
    /// check alone would let a folder that is no game, such as Documents, be read.
    fn check_readable(&self, path: &str) -> WbResult<PathBuf> {
        let (Some(exe), Some(dir)) = (&self.exe, &self.dir) else {
            return Err(TypedFailure::new(
                "TargetNotSet",
                "reading game files needs both the game program and its folder declared",
                "send SetTarget with the session's game program and folder first",
            ));
        };
        if !exe.starts_with(dir) {
            return Err(TypedFailure::new(
                "OutsideTarget",
                "the declared game program is not inside the declared game folder",
                "declare the folder the game program is installed in",
            ));
        }
        let resolved = resolve_local(path, "the game file")?;
        if !resolved.starts_with(dir) {
            return Err(TypedFailure::new(
                "OutsideTarget",
                format!("`{path}` is not inside the session's game folder"),
                "read only files in the configured game folder",
            ));
        }
        if !resolved.is_file() {
            return Err(TypedFailure::new(
                "BadTargetPath",
                format!("`{path}` is not a file"),
                "name one file in the game folder",
            ));
        }
        let readable = resolved
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| {
                READABLE_EXTENSIONS
                    .iter()
                    .any(|r| e.eq_ignore_ascii_case(r))
            });
        if !readable {
            return Err(TypedFailure::new(
                "TargetFileTypeRefused",
                format!("`{path}` is not an .exe, .dll, or .dat file"),
                "read only the game's program, library, and metadata files",
            ));
        }
        Ok(resolved)
    }

    /// Opens a readable game file, and gives its size, which is within the limit.
    fn open_readable(&self, path: &str) -> WbResult<(PathBuf, std::fs::File, u64)> {
        let resolved = self.check_readable(path)?;
        let file = std::fs::File::open(&resolved).map_err(|e| target_read_failed(path, e))?;
        let size = file
            .metadata()
            .map_err(|e| target_read_failed(path, e))?
            .len();
        if size > MAX_TARGET_FILE_BYTES {
            return Err(target_too_large(path));
        }
        Ok((resolved, file, size))
    }

    fn file_info(&self, path: &str) -> WbResult<StageSpec> {
        use sha2::{Digest, Sha256};
        let (resolved, file, _) = self.open_readable(path)?;
        // The size is what was hashed, and a file that grows meanwhile stays bounded.
        let mut file = file.take(MAX_TARGET_FILE_BYTES + 1);
        let mut hasher = Sha256::new();
        let mut buf = vec![0u8; 1024 * 1024];
        let mut size = 0u64;
        loop {
            let n = match file.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(target_read_failed(path, e)),
            };
            hasher.update(&buf[..n]);
            size += n as u64;
        }
        if size > MAX_TARGET_FILE_BYTES {
            return Err(target_too_large(path));
        }
        Ok(StageSpec {
            path: plain_path(&resolved).display().to_string(),
            size,
            sha256: crate::crypto::hex(&hasher.finalize()),
        })
    }

    fn read_file(&self, path: &str, offset: u64, len: u32) -> WbResult<TargetFileChunk> {
        let bad_range = |why: String| {
            TypedFailure::new(
                "BadReadRange",
                why,
                "read inside the size TargetFileInfo reported, in smaller pieces",
            )
        };
        let (_, mut file, size) = self.open_readable(path)?;
        if len == 0 || len > MAX_READ_CHUNK {
            return Err(bad_range(format!(
                "a read takes 1 to {MAX_READ_CHUNK} bytes, not {len}"
            )));
        }
        if offset > size {
            return Err(bad_range(format!(
                "offset {offset} is past the end of the {size}-byte file"
            )));
        }
        file.seek(SeekFrom::Start(offset))
            .map_err(|e| target_read_failed(path, e))?;
        let mut bytes = Vec::with_capacity((size - offset).min(u64::from(len)) as usize);
        file.take(u64::from(len))
            .read_to_end(&mut bytes)
            .map_err(|e| target_read_failed(path, e))?;
        Ok(TargetFileChunk {
            offset,
            data: base64::engine::general_purpose::STANDARD.encode(bytes),
        })
    }
}

/// The kinds of game file the harness may read: programs, libraries, and metadata.
const READABLE_EXTENSIONS: [&str; 3] = ["exe", "dll", "dat"];

fn target_read_failed(path: &str, e: std::io::Error) -> TypedFailure {
    TypedFailure::new(
        "TargetReadFailed",
        format!("could not read `{path}`: {e}"),
        "check the file is readable and no update of the game is running",
    )
}

fn target_too_large(path: &str) -> TypedFailure {
    TypedFailure::new(
        "TargetFileTooLarge",
        format!("`{path}` is larger than {MAX_TARGET_FILE_BYTES} bytes"),
        "copy the file to the harness PC by hand",
    )
}

/// Resolves `text`, an absolute path on a local drive, to the real file it names. Network,
/// device, relative, `..`, and alternate-stream paths are refused before anything is
/// touched, and so is a path that only resolves through a network share.
fn resolve_local(text: &str, what: &str) -> WbResult<PathBuf> {
    let t = text.trim();
    let bad = |why: &str| {
        TypedFailure::new(
            "BadTargetPath",
            format!("{what} `{t}` {why}"),
            "use the full local path, such as C:\\Games\\Game\\game.exe",
        )
    };
    if t.is_empty() {
        return Err(bad("is empty"));
    }
    if t.contains('\0') {
        return Err(bad("contains a NUL character"));
    }
    if t.starts_with("\\\\") || t.starts_with("//") {
        return Err(bad("is a network or device path"));
    }
    let path = Path::new(t);
    if !path.is_absolute() {
        return Err(bad("is not an absolute path"));
    }
    if path
        .components()
        .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
    {
        return Err(bad("contains `..` or `.`"));
    }
    #[cfg(windows)]
    {
        let local_drive = path.components().next().is_some_and(
            |c| matches!(c, Component::Prefix(p) if matches!(p.kind(), std::path::Prefix::Disk(_))),
        );
        if !local_drive || t.get(2..).is_some_and(|rest| rest.contains(':')) {
            return Err(bad("is not a plain path on a drive letter"));
        }
    }
    let real = std::fs::canonicalize(path).map_err(|e| bad(&format!("was not found: {e}")))?;
    #[cfg(windows)]
    {
        let on_drive = real.components().next().is_some_and(|c| {
            matches!(c, Component::Prefix(p) if matches!(p.kind(), std::path::Prefix::VerbatimDisk(_)))
        });
        if !on_drive {
            return Err(bad("resolves to a network share"));
        }
    }
    Ok(real)
}

fn require_program(path: &Path, text: &str) -> WbResult<()> {
    let is_exe = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("exe"));
    if !path.is_file() || !is_exe {
        return Err(TypedFailure::new(
            "BadTargetPath",
            format!("`{text}` is not an .exe file"),
            "name the installed program's .exe",
        ));
    }
    Ok(())
}

/// Refuses a game folder so broad it would let any program start: a drive root, the
/// Windows folder or anything in it, or a top folder such as Program Files or Users.
fn refuse_broad_folder(dir: &Path, text: &str) -> WbResult<()> {
    let broad = |why: &str| {
        TypedFailure::new(
            "BadTargetPath",
            format!("the game folder `{text}` {why}"),
            "pass the folder the game itself is installed in",
        )
    };
    if dir.parent().is_none() || dir.components().count() <= 2 {
        return Err(broad("is a whole drive"));
    }
    let resolved = |var: &str| {
        std::env::var_os(var)
            .map(PathBuf::from)
            .and_then(|p| std::fs::canonicalize(p).ok())
    };
    for var in ["SystemRoot", "windir"] {
        if let Some(windows) = resolved(var)
            && dir.starts_with(&windows)
        {
            return Err(broad("is inside the Windows folder"));
        }
    }
    for var in [
        "ProgramFiles",
        "ProgramFiles(x86)",
        "ProgramW6432",
        "ProgramData",
        "USERPROFILE",
        "PUBLIC",
        "LOCALAPPDATA",
        "APPDATA",
    ] {
        if let Some(top) = resolved(var)
            && (top == dir || top.starts_with(dir))
        {
            return Err(broad("holds more than one program's install"));
        }
    }
    Ok(())
}

/// `path` without the `\\?\` prefix canonicalizing adds to a drive path, which some
/// programs mishandle as their working folder.
fn plain_path(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    match text.strip_prefix(r"\\?\") {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => PathBuf::from(rest),
        _ => path.to_path_buf(),
    }
}

fn part_path(path: &Path) -> PathBuf {
    PathBuf::from(format!("{}.part", path.display()))
}

/// The listening agent. One connection is served at a time; that matches one harness and
/// keeps desktop state and approval unambiguous.
pub struct AgentServer {
    config: AgentServerConfig,
    desktop: Box<dyn Desktop>,
    listener: TcpListener,
    local_addr: SocketAddr,
    endpoint_ip: IpAddr,
    pairing: PairingState,
    approval: ApprovalState,
    audit: AuditLog,
    staging: Staging,
    paired_saved: Option<String>,
    /// What the current connection declared with `SetTarget`; cleared per connection.
    target: Option<InstalledTarget>,
}

impl AgentServer {
    /// Binds the listener and loads any existing pairing file.
    pub fn bind(
        config: AgentServerConfig,
        desktop: Box<dyn Desktop>,
    ) -> WbResult<(Self, SocketAddr)> {
        let bind_addr: SocketAddr = match config.bind {
            BindMode::Loopback => SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), config.port),
            BindMode::Lan => {
                let ip = lan_local_ip().unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED));
                SocketAddr::new(ip, config.port)
            }
        };
        let listener = TcpListener::bind(bind_addr).map_err(|e| {
            let code = (e.raw_os_error().unwrap_or(0)) & 0xFFFF;
            if code == 10048 {
                TypedFailure::new(
                    "PortInUse",
                    format!("port {} is already in use", config.port),
                    format!("close the other process or start the agent with --port <other> (default {})", DEFAULT_PORT),
                )
            } else {
                TypedFailure::new(
                    "BindFailed",
                    format!("could not listen on {bind_addr}: {e}"),
                    "check that the network address exists and the port is free",
                )
            }
        })?;
        let local_addr = listener
            .local_addr()
            .map_err(|e| TypedFailure::new("BindFailed", e.to_string(), "restart the agent"))?;
        let endpoint_ip = if local_addr.ip().is_unspecified() {
            lan_local_ip().unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST))
        } else {
            local_addr.ip()
        };
        let pairing = match pin_store::load_agent_pairing(&config.pairing_path)? {
            Some(saved) => PairingState::from_paired(
                config.identity.fingerprint.clone(),
                saved.device_id.clone(),
                saved.client_fingerprint.clone(),
                saved.client_cert()?,
                saved.paired_at,
            )
            .with_timeout_ms(config.pair_timeout_ms)
            .with_auto_confirm(config.auto_confirm),
            None => PairingState::fresh(config.identity.fingerprint.clone(), config.auto_confirm)
                .with_timeout_ms(config.pair_timeout_ms),
        };
        let paired_saved = pairing.paired_info().map(|p| p.device_id.clone());
        let audit = AuditLog::new(config.log_path.clone());
        let staging = Staging::new(config.staging_root.clone());
        let server = Self {
            config,
            desktop,
            listener,
            local_addr,
            endpoint_ip,
            pairing,
            approval: ApprovalState::default(),
            audit,
            staging,
            paired_saved,
            target: None,
        };
        Ok((server, local_addr))
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn endpoint(&self) -> String {
        format!("{}:{}", self.endpoint_ip, self.local_addr.port())
    }

    pub fn is_paired(&self) -> bool {
        self.pairing.is_paired()
    }

    pub fn pairing_code(&self) -> Option<String> {
        self.pairing.code().map(str::to_string)
    }

    pub fn pairing_state(&self) -> &PairingState {
        &self.pairing
    }

    /// The person on the game machine pressed Confirm.
    pub fn confirm_agent(&mut self) -> WbResult<PairStatus> {
        let now = makingrest_wbcore::error::now_ms();
        let status = self.pairing.confirm_agent(now)?;
        if status.paired {
            self.persist_pairing()?;
        }
        Ok(status)
    }

    /// Nonblocking accept used by the installer flow: serves one connection if one is
    /// waiting, otherwise returns `false`.
    pub fn poll_once(&mut self) -> WbResult<bool> {
        let _ = self.listener.set_nonblocking(true);
        match self.listener.accept() {
            Ok((stream, peer)) => {
                let _ = stream.set_nonblocking(false);
                if !peer_allowed(self.config.bind, peer) {
                    return Ok(false);
                }
                self.handle_connection(stream)?;
                Ok(true)
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => Ok(false),
            Err(e) => Err(TypedFailure::new(
                "AcceptFailed",
                format!("accept failed: {e}"),
                "restart the agent",
            )),
        }
    }

    pub fn desktop(&mut self) -> &mut dyn Desktop {
        self.desktop.as_mut()
    }

    /// Serves connections until `stop` is set. Nonblocking accept with a short sleep.
    pub fn serve_until(&mut self, stop: &AtomicBool) {
        self.serve_with(stop, |_| {});
    }

    /// `serve_until`, calling `tick` between connections so a console can show the pairing
    /// code while the agent waits for a harness.
    pub fn serve_with(&mut self, stop: &AtomicBool, mut tick: impl FnMut(&mut Self)) {
        let _ = self.listener.set_nonblocking(true);
        while !stop.load(Ordering::Relaxed) {
            tick(self);
            match self.listener.accept() {
                Ok((stream, peer)) => {
                    if !peer_allowed(self.config.bind, peer) {
                        continue;
                    }
                    let _ = stream.set_nonblocking(false);
                    let _ = self.handle_connection(stream);
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    }

    /// Serves exactly one accepted connection (blocking accept). Used by tests.
    pub fn accept_one(&mut self) -> WbResult<()> {
        let (stream, peer) = self
            .listener
            .accept()
            .map_err(|e| TypedFailure::new("AcceptFailed", e.to_string(), "restart the agent"))?;
        if !peer_allowed(self.config.bind, peer) {
            return Err(TypedFailure::new(
                "PeerNotPrivate",
                format!("peer {peer} is outside the private LAN"),
                "connect from the same private LAN (10/8, 172.16/12, 192.168/16)",
            ));
        }
        self.handle_connection(stream)
    }

    fn handle_connection(&mut self, stream: TcpStream) -> WbResult<()> {
        let (mut tls, peer) =
            transport::accept(stream, &self.config.identity, Duration::from_secs(10))?;
        // A declared installed target lasts only as long as the connection that made it.
        self.target = None;
        let hello: Hello = match framing::read_json(&mut tls, Some(KIND_HELLO)) {
            Ok(hello) => hello,
            Err(FrameError::Io(e)) if is_close_error(&e) => return Ok(()),
            Err(e) => return Err(frame_to_typed(e)),
        };
        tls.set_read_timeout(Some(Duration::from_secs(60)));
        tls.set_write_timeout(Some(Duration::from_secs(10)));
        let server_hello = Hello {
            protocol: PROTOCOL,
            version: self.config.agent_version.clone(),
            role: "agent".into(),
            device_id: self.pairing.paired_info().map(|p| p.device_id.clone()),
            cert_fp: self.config.identity.fingerprint.clone(),
            capabilities: vec![
                "screen".into(),
                CAP_RECORD.into(),
                "windows".into(),
                "ui_tree".into(),
                "input".into(),
                "ocr".into(),
                "stage".into(),
                "launch".into(),
                "launch_target".into(),
                CAP_READ_TARGET.into(),
                "kill".into(),
                "pairing".into(),
            ],
        };
        framing::write_json(&mut tls, KIND_HELLO, &server_hello).map_err(frame_to_typed)?;

        let pin_ok = self
            .pairing
            .paired_info()
            .map(|p| p.client_fp == peer.fingerprint)
            .unwrap_or(true);

        loop {
            let request: Request = match framing::read_json(&mut tls, Some(KIND_REQUEST)) {
                Ok(req) => req,
                Err(FrameError::Io(e)) if is_close_error(&e) => break,
                Err(_) => break,
            };
            let id = request.id;
            let op_name = request.op.name().to_string();
            let window_id = request.op.window();
            let response = match self.dispatch(
                request,
                &peer.fingerprint,
                &peer.der,
                &hello,
                pin_ok,
                Duration::from_secs(10),
            ) {
                Ok(result) => Response::ok(id, result),
                Err(e) => Response::err(id, e.into()),
            };
            let ok = response.ok;
            let error_code = response
                .error
                .as_ref()
                .map(|e| e.code.clone())
                .unwrap_or_else(|| "ok".into());
            let bytes = serde_json::to_vec(&response.result)
                .map(|v| v.len() as u64)
                .unwrap_or(0);
            let device = self.pairing.paired_info().map(|p| p.device_id.clone());
            self.audit
                .record(device.as_deref(), &op_name, window_id, &error_code, bytes);
            let _ = ok;
            if framing::write_json(&mut tls, KIND_RESPONSE, &response).is_err() {
                break;
            }
        }
        Ok(())
    }

    fn dispatch(
        &mut self,
        request: Request,
        peer_fp: &str,
        peer_der: &[u8],
        hello: &Hello,
        pin_ok: bool,
        timeout: Duration,
    ) -> WbResult<Value> {
        let now = makingrest_wbcore::error::now_ms();
        if hello.protocol != PROTOCOL {
            return Err(TypedFailure::new(
                "AgentProtocolMismatch",
                format!(
                    "harness speaks protocol {}, agent supports {PROTOCOL}",
                    hello.protocol
                ),
                "update the harness or the agent so both use the same protocol",
            ));
        }
        if !pin_ok {
            return Err(TypedFailure::new(
                "AgentTlsPinMismatch",
                "the harness certificate does not match this agent's paired certificate",
                "unpair and pair again from the harness",
            ));
        }
        match request.op {
            Op::Ping => Ok(json!({
                "version": self.config.agent_version,
                "device_id": self.pairing.device_id(),
                "paired": self.pairing.is_paired(),
            })),
            Op::PairBegin {
                client_cert_fp,
                client_nonce,
                client_cert_der: _,
            } => {
                if client_cert_fp != peer_fp {
                    return Err(TypedFailure::new(
                        "PairClientMismatch",
                        "the client certificate fingerprint in PairBegin does not match the TLS connection",
                        "start pairing again from the harness",
                    ));
                }
                let server_nonce =
                    self.pairing
                        .begin(peer_fp, &client_nonce, peer_der.to_vec(), now)?;
                let challenge = PairChallenge {
                    server_cert_fp: self.config.identity.fingerprint.clone(),
                    server_cert_der: pin_store::encode_der(&self.config.identity.cert_der),
                    server_nonce,
                    device_id: self.pairing.device_id().to_string(),
                    endpoint: self.endpoint(),
                    agent_version: self.config.agent_version.clone(),
                    protocol: PROTOCOL,
                };
                serde_json::to_value(challenge).map_err(|e| {
                    TypedFailure::new("AgentEncodeFailed", e.to_string(), "report this as a bug")
                })
            }
            Op::PairConfirm { code } => {
                let status = self.pairing.confirm_client(peer_fp, &code, now)?;
                if status.paired {
                    self.persist_pairing()?;
                }
                serde_json::to_value(status).map_err(|e| {
                    TypedFailure::new("AgentEncodeFailed", e.to_string(), "report this as a bug")
                })
            }
            Op::PairPoll => {
                let status = self.pairing.poll(now)?;
                if status.paired {
                    self.persist_pairing()?;
                }
                serde_json::to_value(status).map_err(|e| {
                    TypedFailure::new("AgentEncodeFailed", e.to_string(), "report this as a bug")
                })
            }
            Op::Unpair => {
                if !self.pairing.is_paired() {
                    return Err(TypedFailure::new(
                        "AgentUnpaired",
                        "the agent is not paired",
                        "pair from the harness first",
                    ));
                }
                if !self.pairing.verify(request.device_id.as_deref(), peer_fp) {
                    return Err(self.paired_refusal(request.device_id.as_deref(), peer_fp));
                }
                self.pairing.unpair();
                let _ = std::fs::remove_file(&self.config.pairing_path);
                self.paired_saved = None;
                self.approval.clear();
                Ok(json!({"paired": false}))
            }
            op => {
                if !self.pairing.is_paired() {
                    return Err(TypedFailure::new(
                        "AgentUnpaired",
                        "the agent is paired with no harness yet",
                        "pair from the harness with `makingrest-wb agent pair --endpoint <host:port>`",
                    ));
                }
                if !self.pairing.verify(request.device_id.as_deref(), peer_fp) {
                    return Err(self.paired_refusal(request.device_id.as_deref(), peer_fp));
                }
                self.dispatch_desktop(op, timeout)
            }
        }
    }

    fn paired_refusal(&self, device: Option<&str>, peer_fp: &str) -> TypedFailure {
        let info = self.pairing.paired_info();
        if let Some(info) = info
            && info.client_fp != peer_fp
        {
            return TypedFailure::new(
                "AgentTlsPinMismatch",
                "this agent is paired with a different harness certificate",
                "use the paired harness, or unpair and pair again",
            );
        }
        TypedFailure::new(
            "PairedToOtherHarness",
            format!(
                "request device id {:?} does not match the paired device {}",
                device,
                info.map(|p| p.device_id.as_str()).unwrap_or("?")
            ),
            "pair this harness with the agent, or unpair the old harness first",
        )
    }

    fn persist_pairing(&mut self) -> WbResult<()> {
        let Some(info) = self.pairing.paired_info().cloned() else {
            return Ok(());
        };
        if self.paired_saved.as_deref() == Some(info.device_id.as_str()) {
            return Ok(());
        }
        let record = AgentPairing {
            device_id: info.device_id.clone(),
            client_fingerprint: info.client_fp.clone(),
            client_cert_der: pin_store::encode_der(&info.client_cert_der),
            server_cert_der: pin_store::encode_der(&self.config.identity.cert_der),
            server_key_der: pin_store::encode_der(&self.config.identity.key_der),
            server_fingerprint: self.config.identity.fingerprint.clone(),
            agent_version: self.config.agent_version.clone(),
            protocol: PROTOCOL,
            endpoint: Some(self.endpoint()),
            paired_at: info.paired_at,
        };
        pin_store::save_agent_pairing(&self.config.pairing_path, &record)?;
        self.paired_saved = Some(info.device_id);
        Ok(())
    }

    fn declared_target(&self) -> WbResult<&InstalledTarget> {
        self.target.as_ref().ok_or_else(|| {
            TypedFailure::new(
                "TargetNotSet",
                "this connection declared no installed target",
                "send SetTarget with the session's game program or folder first",
            )
        })
    }

    fn dispatch_desktop(&mut self, op: Op, timeout: Duration) -> WbResult<Value> {
        match op {
            Op::Monitors => {
                let monitors = self.desktop.monitors().map_err(desktop_err)?;
                Ok(json!(monitors))
            }
            Op::Windows => {
                let windows = self.desktop.windows().map_err(desktop_err)?;
                Ok(json!(windows))
            }
            Op::WindowAt { x, y } => {
                let id = self.desktop.window_at(x, y).map_err(desktop_err)?;
                Ok(json!(id))
            }
            Op::WindowAtInput { x, y } => {
                let id = self.desktop.window_at_input(x, y).map_err(desktop_err)?;
                Ok(json!(id))
            }
            Op::WindowPassesInput { window } => {
                let passes = self
                    .desktop
                    .window_passes_input(window)
                    .map_err(desktop_err)?;
                Ok(json!(passes))
            }
            Op::Foreground => {
                let id = self.desktop.foreground().map_err(desktop_err)?;
                Ok(json!(id))
            }
            Op::Focus { window } => {
                self.approval.check_window(window)?;
                self.desktop.focus(window).map_err(desktop_err)?;
                Ok(json!({}))
            }
            Op::Capture { target } => {
                let target: CaptureTarget = (&target).into();
                // The harness cannot ask for a fresh frame over the wire, and it compares
                // captures to tell whether the screen has settled, so each one is a real
                // look rather than a frame kept from the last request.
                let capture = self.desktop.capture_fresh(&target).map_err(desktop_err)?;
                serde_json::to_value(wire_capture(capture)?).map_err(|e| {
                    TypedFailure::new("AgentEncodeFailed", e.to_string(), "report this as a bug")
                })
            }
            Op::Record { target, due_ms } => {
                if due_ms.is_empty()
                    || due_ms.len() > MAX_RECORD_FRAMES
                    || !due_ms.is_sorted()
                    || due_ms.last().is_some_and(|ms| *ms > MAX_RECORD_MS)
                {
                    return Err(TypedFailure::new(
                        "BadRecording",
                        format!(
                            "a recording takes 1 to {MAX_RECORD_FRAMES} times in ascending order, none past {MAX_RECORD_MS} ms"
                        ),
                        "ask for fewer frames or a shorter recording",
                    ));
                }
                let target: CaptureTarget = (&target).into();
                let due: Vec<Duration> = due_ms.into_iter().map(Duration::from_millis).collect();
                // The harness stops a recording by hanging up, which costs the agent no
                // more than the rest of these few frames.
                let taken = makingrest_control::record_frames(
                    self.desktop.as_mut(),
                    &target,
                    &due,
                    &makingrest_control::StopSignal::default(),
                )
                .map_err(desktop_err)?;
                // Encoding is slow, so it waits until the last frame is in.
                let mut frames = Vec::with_capacity(taken.len());
                let mut size = 0;
                for t in taken {
                    let frame = WireTimedCapture {
                        capture: wire_capture(t.capture)?,
                        at_ms: t.at.as_millis() as u64,
                        windows: t.windows,
                    };
                    size += frame.capture.png.len();
                    check_recording_size(size)?;
                    frames.push(frame);
                }
                serde_json::to_value(frames).map_err(|e| {
                    TypedFailure::new("AgentEncodeFailed", e.to_string(), "report this as a bug")
                })
            }
            Op::Perform { action } => {
                self.approval.check_action(self.desktop.as_mut(), &action)?;
                self.desktop.perform(&action).map_err(desktop_err)?;
                Ok(json!({}))
            }
            Op::UiTree { window, limits } => {
                let limits: makingrest_control::TreeLimits = (&limits).into();
                let node = self.desktop.ui_tree(window, limits).map_err(desktop_err)?;
                Ok(json!(node))
            }
            Op::ReadText { png } => {
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(&png)
                    .map_err(|e| {
                        TypedFailure::new(
                            "BadFrame",
                            format!("frame is not valid base64: {e}"),
                            "re-send the capture",
                        )
                    })?;
                let frame = Frame::from_png(&bytes).map_err(|e| {
                    TypedFailure::new(
                        "BadFrame",
                        format!("frame is not a readable PNG: {e}"),
                        "re-send the capture",
                    )
                })?;
                let lines = self.desktop.read_text(&frame).map_err(desktop_err)?;
                Ok(json!(lines))
            }
            Op::CloseWindow { window } => {
                self.approval.check_window(window)?;
                self.desktop.close_window(window).map_err(desktop_err)?;
                Ok(json!({}))
            }
            Op::Locked => Ok(json!(self.desktop.locked())),
            Op::Identify { duration_ms } => {
                self.approval.require_window()?;
                self.desktop
                    .identify(Duration::from_millis(duration_ms))
                    .map_err(desktop_err)?;
                Ok(json!({}))
            }
            Op::ApproveWindow { window } => {
                let windows = self.desktop.windows().map_err(desktop_err)?;
                if !windows.iter().any(|w| w.id == window) {
                    return Err(TypedFailure::new(
                        "WindowNotFound",
                        format!("no visible window with id {window}"),
                        "list windows with `makingrest-wb agent windows` and approve a visible id",
                    ));
                }
                self.approval.approve(window);
                Ok(json!({"approved_window": window}))
            }
            Op::ReleaseApproval => {
                self.approval.clear();
                Ok(json!({}))
            }
            Op::StageBegin { files } => self.staging.begin(&files),
            Op::StageChunk { path, offset, data } => self.staging.chunk(&path, offset, &data),
            Op::StageCommit { path } => self.staging.commit(&path),
            Op::Launch {
                path,
                args,
                workdir,
            } => {
                // No approved window is needed: only a file this paired harness staged
                // can start, and the program's windows still take no input, focus, or
                // close until one of them is approved.
                let pid = self.staging.launch(&path, &args, workdir.as_deref())?;
                self.approval.record_launch(pid);
                Ok(json!({"pid": pid}))
            }
            Op::Kill { pid } => {
                self.approval.check_kill(pid)?;
                kill_pid(pid)?;
                Ok(json!({"pid": pid}))
            }
            Op::SetTarget { exe, dir } => {
                let declared = InstalledTarget::declare(exe.as_deref(), dir.as_deref())?;
                if let Some(current) = &self.target
                    && *current != declared
                {
                    return Err(TypedFailure::new(
                        "TargetAlreadySet",
                        "this connection already declared a different installed target",
                        "reconnect to declare another target",
                    ));
                }
                let reply = json!({
                    "exe": declared.exe.as_deref().map(|p| plain_path(p).display().to_string()),
                    "dir": declared.dir.as_deref().map(|p| plain_path(p).display().to_string()),
                });
                self.target = Some(declared);
                Ok(reply)
            }
            Op::LaunchTarget { path, args } => {
                // Like Launch, no approved window is needed: only the program the session
                // declared, or one in its game folder, starts, and its windows take no
                // input until one of them is approved.
                let (pid, exe) = self.declared_target()?.launch(&path, &args)?;
                self.approval.record_launch(pid);
                Ok(json!({"pid": pid, "path": exe.display().to_string()}))
            }
            Op::TargetFileInfo { path } => Ok(json!(self.declared_target()?.file_info(&path)?)),
            Op::ReadTargetFile { path, offset, len } => Ok(json!(
                self.declared_target()?.read_file(&path, offset, len)?
            )),
            // Pairing ops are handled before dispatch_desktop.
            Op::Ping
            | Op::PairBegin { .. }
            | Op::PairConfirm { .. }
            | Op::PairPoll
            | Op::Unpair => {
                let _ = timeout;
                Ok(json!({}))
            }
        }
    }
}

fn is_close_error(e: &std::io::Error) -> bool {
    matches!(
        e.kind(),
        std::io::ErrorKind::UnexpectedEof
            | std::io::ErrorKind::ConnectionReset
            | std::io::ErrorKind::ConnectionAborted
            | std::io::ErrorKind::NotConnected
            | std::io::ErrorKind::BrokenPipe
    )
}

fn wire_capture(capture: makingrest_control::Capture) -> WbResult<WireCapture> {
    let png = capture.frame.to_png().map_err(|e| {
        TypedFailure::new(
            "CaptureEncodeFailed",
            format!("could not encode the captured frame: {e}"),
            "check the agent's desktop session",
        )
    })?;
    Ok(WireCapture {
        png: base64::engine::general_purpose::STANDARD.encode(png),
        area: capture.area,
        method: capture.method,
    })
}

/// Refuses a recording whose encoded frames add up to more than one reply may hold, with
/// room left for the window lists. A reply over the limit would only drop the connection,
/// which tells the harness nothing.
fn check_recording_size(encoded: usize) -> WbResult<()> {
    if encoded <= framing::MAX_FRAME_BYTES - 1024 * 1024 {
        return Ok(());
    }
    Err(TypedFailure::new(
        "RecordingTooLarge",
        "the recorded frames are too large for one reply",
        "capture the frames one by one, or record a smaller window",
    ))
}

fn desktop_err(e: makingrest_control::ControlError) -> TypedFailure {
    use makingrest_control::ControlError;
    match e {
        ControlError::Unsupported(m) => TypedFailure::new(
            "Unsupported",
            m,
            "use a backend that supports this operation, or a different window",
        ),
        ControlError::Refused(m) => {
            TypedFailure::new("Refused", m, "respect the approved window scope")
        }
        ControlError::Stopped => {
            TypedFailure::new("Stopped", "the person asked to stop", "start again")
        }
        ControlError::NotFound(m) => {
            TypedFailure::new("NotFound", m, "check the window id and desktop session")
        }
        ControlError::Gone(m) => TypedFailure::new("Gone", m, "relist windows and retry"),
        ControlError::Timeout(m) => TypedFailure::new("Timeout", m, "retry or increase the wait"),
        ControlError::Failed(m) => {
            TypedFailure::new("AgentDesktopFailed", m, "check the agent's desktop session")
        }
    }
}

fn frame_to_typed(e: FrameError) -> TypedFailure {
    TypedFailure::new(
        e.code(),
        e.to_string(),
        "check that the harness and agent use the same protocol",
    )
}

fn peer_allowed(mode: BindMode, peer: SocketAddr) -> bool {
    match mode {
        BindMode::Loopback => peer.ip().is_loopback(),
        BindMode::Lan => is_lan_ip(peer.ip()),
    }
}

/// Private IPv4 ranges allowed on the LAN, plus link-local.
pub fn is_lan_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_lan_v4(v4),
        IpAddr::V6(v6) => v6.is_unique_local() || v6.is_unicast_link_local(),
    }
}

fn is_lan_v4(v4: Ipv4Addr) -> bool {
    let o = v4.octets();
    o[0] == 10
        || (o[0] == 172 && (16..=31).contains(&o[1]))
        || (o[0] == 192 && o[1] == 168)
        || (o[0] == 169 && o[1] == 254)
        || (o[0] == 100 && (64..=127).contains(&o[1]))
}

fn lan_local_ip() -> Option<IpAddr> {
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("8.8.8.8:80").ok()?;
    let ip = sock.local_addr().ok()?.ip();
    is_lan_ip(ip).then_some(ip)
}

fn kill_pid(pid: u32) -> WbResult<()> {
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess};
        let handle = unsafe { OpenProcess(PROCESS_TERMINATE, false, pid) }.map_err(|e| {
            TypedFailure::new(
                "KillFailed",
                format!("could not open pid {pid}: {e}"),
                "the process may have exited already",
            )
        })?;
        let res = unsafe { TerminateProcess(handle, 1) };
        unsafe {
            let _ = CloseHandle(handle);
        }
        res.map_err(|e| {
            TypedFailure::new(
                "KillFailed",
                format!("could not terminate pid {pid}: {e}"),
                "kill it manually on the game machine",
            )
        })
    }
    #[cfg(not(windows))]
    {
        let _ = pid;
        Err(TypedFailure::unsupported(
            "kill is built for Windows",
            "stop the process manually",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_recording_too_large_for_one_reply_is_refused_by_name() {
        assert!(check_recording_size(framing::MAX_FRAME_BYTES / 2).is_ok());
        let refused = check_recording_size(framing::MAX_FRAME_BYTES).unwrap_err();
        assert_eq!(refused.code, "RecordingTooLarge");
    }
}
