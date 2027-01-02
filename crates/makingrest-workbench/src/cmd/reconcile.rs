//! `makingrest-wb db reconcile`: what is known of one build of a game, brought to the next one.

use super::artifact::{self, Format, NamedOffsetMode, ReadAs, Ue4ssAddressMode};
use crate::common;
use crate::remote_target::local_copy;
use clap::Args;
use makingrest_bindb::BinaryDb;
use makingrest_bindb::reconcile::{self, ArtifactGraph, DiffRows, Input, Plan};
use makingrest_dump::{cs2_dumper, unity_assets};
use makingrest_re::{DirectAnalysis, ReConfig, diff_all};
use makingrest_static::PeFile;
use makingrest_wbcore::{BinaryId, TypedFailure, WbResult};
use serde::Serialize;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

/// The most files of one directory. More is a game folder, not one of dumps.
const MOST_FILES: usize = 4096;

#[derive(Args)]
pub struct ReconcileArgs {
    /// The binary of the old build.
    #[arg(long, value_name = "FILE")]
    from: PathBuf,
    /// The SHA-256 the old binary must have. Needed.
    #[arg(long, value_name = "SHA256", value_parser = artifact::parse_sha256)]
    from_sha256: Option<String>,
    /// The binary of the new build.
    #[arg(long, value_name = "FILE")]
    to: PathBuf,
    /// The SHA-256 the new binary must have. Needed.
    #[arg(long, value_name = "SHA256", value_parser = artifact::parse_sha256)]
    to_sha256: Option<String>,
    /// The module name in facts and dumps. The file name of --to if left out.
    #[arg(long)]
    module: Option<String>,
    /// A directory with only dumps of the old build: schemas, roots, mappings, engine dumps.
    /// Every file must be readable. Can be given several times.
    #[arg(long, value_name = "DIR", requires = "to_artifacts")]
    from_artifacts: Vec<PathBuf>,
    /// The same for the new build.
    #[arg(long, value_name = "DIR", requires = "from_artifacts")]
    to_artifacts: Vec<PathBuf>,
    /// A directory with Unity bundles or serialized files of the old build, for its joints.
    /// Other files in it are listed and left out. Can be given several times.
    #[arg(long, value_name = "DIR", requires = "to_models")]
    from_models: Vec<PathBuf>,
    /// The same for the new build.
    #[arg(long, value_name = "DIR", requires = "from_models")]
    to_models: Vec<PathBuf>,
    /// A list of named offsets of the old build.
    #[arg(long, value_name = "FILE", requires_all = ["to_offsets", "offset_mode"])]
    from_offsets: Option<PathBuf>,
    /// The same for the new build.
    #[arg(long, value_name = "FILE", requires = "from_offsets")]
    to_offsets: Option<PathBuf>,
    /// What the values of both lists are.
    #[arg(long, value_enum, requires = "from_offsets")]
    offset_mode: Option<NamedOffsetMode>,
    /// Do not compare the code of the builds. Addresses then follow only signatures and names.
    #[arg(long)]
    skip_native_diff: bool,
    /// Most items shown of each list. Counts and the worklist are always complete.
    #[arg(long, default_value_t = 50)]
    limit: usize,
    /// Store the plan, all of it or nothing. Without this nothing is written.
    #[arg(long)]
    apply: bool,
}

struct Build {
    /// The file to read, and where it is from.
    file: PathBuf,
    origin: PathBuf,
    sha256: String,
    bytes: Vec<u8>,
}

fn build(side: &str, path: &Path, pin: Option<String>) -> WbResult<Build> {
    let Some(pin) = pin else {
        return Err(TypedFailure::new(
            "BuildPinMissing",
            format!("nothing says which build --{side} must be"),
            format!("pass --{side}-sha256 with the full SHA-256 of that build"),
        ));
    };
    let source = local_copy(path)?;
    let bytes = std::fs::read(&source.file).map_err(|e| {
        TypedFailure::new(
            "FileReadFailed",
            format!("could not read {}: {e}", path.display()),
            "pass the path of a readable binary",
        )
    })?;
    let sha256 = BinaryId::of_bytes(&bytes).0;
    if sha256 != pin {
        return Err(TypedFailure::new(
            "BuildPinMismatch",
            format!(
                "--{side} {} has SHA-256 {sha256}, not {pin}",
                path.display()
            ),
            "pass the file of that build, or the SHA-256 of this one",
        ));
    }
    Ok(Build {
        file: source.file,
        origin: source.origin,
        sha256,
        bytes,
    })
}

/// Every file under `dir`, in a fixed order.
fn files(dir: &Path) -> WbResult<Vec<PathBuf>> {
    let (mut out, mut open) = (Vec::new(), vec![dir.to_path_buf()]);
    while let Some(at) = open.pop() {
        let unreadable = |e: std::io::Error| {
            TypedFailure::new(
                "ArtifactDirectoryUnreadable",
                format!("could not read the directory {}: {e}", at.display()),
                "pass a readable directory",
            )
        };
        for entry in std::fs::read_dir(&at).map_err(unreadable)? {
            let entry = entry.map_err(unreadable)?;
            // A link is neither, so it cannot make a loop.
            let kind = entry.file_type().map_err(unreadable)?;
            if kind.is_dir() {
                open.push(entry.path());
            } else if kind.is_file() {
                out.push(entry.path());
            }
        }
        if out.len() > MOST_FILES {
            return Err(TypedFailure::new(
                "ArtifactDirectoryTooLarge",
                format!("{} has more than {MOST_FILES} files", dir.display()),
                "pass a directory with only the dumps or models to compare",
            ));
        }
    }
    if out.is_empty() {
        return Err(TypedFailure::new(
            "ArtifactDirectoryEmpty",
            format!("{} has no files", dir.display()),
            "pass the directory with the files of this build",
        ));
    }
    out.sort();
    Ok(out)
}

/// The graphs of one build, and the files of its model directories that are not of Unity.
struct Graphs {
    graphs: Vec<ArtifactGraph>,
    skipped: Vec<PathBuf>,
}

impl Graphs {
    fn read(
        args: &ReconcileArgs,
        module: &str,
        sha256: &str,
        (artifacts, models, offsets): (&[PathBuf], &[PathBuf], Option<&PathBuf>),
    ) -> WbResult<Self> {
        let mut out = Self {
            graphs: Vec::new(),
            skipped: Vec::new(),
        };
        for file in artifacts.iter().map(|dir| files(dir)) {
            for file in file? {
                let bytes = artifact::read_source(&file)?;
                // These two do not say what they are, except by name.
                let name = file.file_stem().unwrap_or_default().to_string_lossy();
                let format = match name.to_ascii_lowercase().as_str() {
                    "buttons" if cs2_dumper::is_cs2_dumper_flat(&bytes) => Format::Cs2DumperButtons,
                    "interfaces" if cs2_dumper::is_cs2_dumper_flat(&bytes) => {
                        Format::Cs2DumperInterfaces
                    }
                    _ => Format::Auto,
                };
                out.add(module, sha256, &file, bytes, format, None)?;
            }
        }
        for file in models.iter().map(|dir| files(dir)) {
            for file in file? {
                // Only the start is needed to tell, and resources can be very large.
                if !is_unity(&file)? {
                    out.skipped.push(file);
                    continue;
                }
                let bytes = artifact::read_source(&file)?;
                out.add(module, sha256, &file, bytes, Format::UnityAssets, None)?;
            }
        }
        if let Some(file) = offsets {
            let bytes = artifact::read_source(file)?;
            let mode = args.offset_mode;
            out.add(module, sha256, file, bytes, Format::NamedOffsets, mode)?;
        }
        Ok(out)
    }

    fn add(
        &mut self,
        module: &str,
        sha256: &str,
        file: &Path,
        bytes: Vec<u8>,
        format: Format,
        offset_mode: Option<NamedOffsetMode>,
    ) -> WbResult<()> {
        let of_file = |mut e: TypedFailure| {
            let name = file.display().to_string();
            if !e.message.contains(&name) {
                e.message = format!("{name}: {}", e.message);
            }
            e
        };
        let read = ReadAs {
            format,
            module: Some(module),
            offset_mode,
            ue4ss_address_mode: Ue4ssAddressMode::Auto,
        };
        let content = artifact::read_content(&read, file, bytes).map_err(of_file)?;
        artifact::binary(Some(sha256.into()), content.binary_id.as_deref()).map_err(of_file)?;
        self.graphs.push(ArtifactGraph {
            name: file.display().to_string(),
            kind: content.kind.into(),
            nodes: content.graph.nodes,
            edges: content.graph.edges,
        });
        Ok(())
    }
}

fn is_unity(file: &Path) -> WbResult<bool> {
    use std::io::Read;
    let mut start = Vec::new();
    std::fs::File::open(file)
        .and_then(|f| f.take(4096).read_to_end(&mut start))
        .map_err(|e| {
            TypedFailure::new(
                "FileReadFailed",
                format!("could not read {}: {e}", file.display()),
                "pass a directory of readable files",
            )
        })?;
    if unity_assets::is_bundle(&start) {
        return Ok(true);
    }
    // The header of a serialized file has the size of the file, so it needs all of it.
    let small = std::fs::metadata(file).is_ok_and(|m| m.len() <= artifact::MAX_SOURCE_BYTES);
    Ok(small && unity_assets::is_serialized_file(&artifact::read_source(file)?))
}

fn compare(old: &Build, new: &Build) -> WbResult<DiffRows> {
    let scratch = makingrest_wbcore::state_dir()
        .join("cache")
        .join("reconcile");
    let engine = DirectAnalysis::from_config(&ReConfig::new(scratch));
    let pages = diff_all(
        &engine,
        (&old.file, &old.sha256),
        (&new.file, &new.sha256),
        &|| false,
    )?;
    Ok(DiffRows {
        identical: pages.identical,
        changed: pages.changed,
        added: pages.added,
        removed: pages.removed,
        unmatched: pages.unmatched,
    })
}

fn list<T: Serialize>(items: &[T], limit: usize) -> Value {
    let shown = &items[..items.len().min(limit)];
    json!({"count": items.len(), "omitted": items.len() - shown.len(), "items": shown})
}

pub fn run(args: ReconcileArgs) -> WbResult<ExitCode> {
    let mut old = build("from", &args.from, args.from_sha256.clone())?;
    let mut new = build("to", &args.to, args.to_sha256.clone())?;
    let module = match &args.module {
        Some(module) => module.clone(),
        None => new
            .origin
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned(),
    };
    let old_graphs = Graphs::read(
        &args,
        &module,
        &old.sha256,
        (
            &args.from_artifacts,
            &args.from_models,
            args.from_offsets.as_ref(),
        ),
    )?;
    let new_graphs = Graphs::read(
        &args,
        &module,
        &new.sha256,
        (
            &args.to_artifacts,
            &args.to_models,
            args.to_offsets.as_ref(),
        ),
    )?;
    let to_size = new.bytes.len() as u64;
    old.bytes = Vec::new();
    let scan = common::signature_scan(PeFile::parse(std::mem::take(&mut new.bytes))?);
    let mut native_diff = if args.skip_native_diff {
        "skipped"
    } else {
        "complete"
    };
    let diff = if args.skip_native_diff {
        None
    } else {
        match compare(&old, &new) {
            Ok(diff) => Some(diff),
            // Zword can return every row while still reporting that its executable-byte discovery
            // was partial. In that case native matches are uncertain, but schema and signature
            // evidence is not; leave native-dependent roles on the worklist instead of losing all
            // of the other reconciliation evidence.
            Err(error) if error.code == "BinaryDiffPartial" => {
                native_diff = "partial_native_roles_quarantined";
                None
            }
            Err(error) => return Err(error),
        }
    };
    let source = common::carry_source();
    let input = Input {
        from: &old.sha256,
        to: &new.sha256,
        module: &module,
        to_path: &new.origin.to_string_lossy(),
        to_size,
        diff: diff.as_ref(),
        old: &old_graphs.graphs,
        new: &new_graphs.graphs,
        scan: &scan,
        source: &source,
    };
    let plan = if args.apply {
        reconcile::apply(common::open_db()?.conn_mut(), &input)?
    } else {
        // A dry run must not even create the DB.
        let db = match BinaryDb::open_read_only(&common::db_path())? {
            Some(db) => db,
            None => BinaryDb::open_in_memory()?,
        };
        reconcile::plan(db.conn(), &input)?
    };
    let skipped: Vec<&PathBuf> = old_graphs
        .skipped
        .iter()
        .chain(&new_graphs.skipped)
        .collect();
    common::print_json(&answer(
        &plan,
        &skipped,
        args.apply,
        args.limit,
        native_diff,
    ))?;
    Ok(ExitCode::SUCCESS)
}

fn answer(
    plan: &Plan,
    skipped: &[&PathBuf],
    applied: bool,
    limit: usize,
    native_diff: &str,
) -> Value {
    json!({
        "ok": true,
        "applied": applied,
        "native_diff": native_diff,
        "from": plan.from,
        "to": plan.to,
        "writes": plan.writes.len(),
        "carried": list(&plan.carried, limit),
        "changed": list(&plan.changed, limit),
        "added": list(&plan.added, limit),
        "removed": list(&plan.removed, limit),
        "quarantined": list(&plan.quarantined, limit),
        "conflicts": list(&plan.conflicts, limit),
        "worklist": plan.worklist,
        "joints": plan.joints,
        "functions": plan.functions,
        "not_reconciled": plan.not_reconciled,
        "skipped_model_files": list(skipped, limit),
    })
}
