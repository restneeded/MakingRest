//! `makingrest-wb artifact import|status|inspect`: engine dumps, Roblox files, Unreal
//! and IDA mappings, UE4SS reflection dumps, Source 2 schemas, roots, buttons, and
//! interfaces, Unity bundles and serialized files, and plain lists of named offsets in the
//! semantic registry.
//!
//! An import says what a file contains, not what is true of a running game. So it writes no
//! facts, and the only validation it adds is what kind of import it is.

use super::unity_assets as unity_decoder;
use crate::common;
use clap::{Args, Subcommand, ValueEnum};
use makingrest_bindb::BinaryDb;
use makingrest_bindb::registry::{
    Adapter, ArtifactFilter, ArtifactIdentity, ArtifactImport, ArtifactSource, Check, Dependency,
    EdgeFilter, ImportContext, NodeFilter, Outcome, Page, Paged, Validation,
};
use makingrest_dump::cs2_dumper::Feed;
use makingrest_dump::named_offsets::{self, OffsetMode};
use makingrest_dump::objectdump::{self, AddressMode};
use makingrest_dump::registry::Projection;
use makingrest_dump::roblox::RobloxFile;
use makingrest_dump::{
    EngineModel, adapters, cs2_dumper, idamap, jmap, registry, roblox, source2, source2_roots,
    unity_assets, usmap,
};
use makingrest_wbcore::menu::sha256_hex;
use makingrest_wbcore::{Confidence, TypedFailure, WbResult};
use serde::Serialize;
use serde_json::{Value, json};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

/// The largest file that is imported.
pub(super) const MAX_SOURCE_BYTES: u64 = 64 * 1024 * 1024;

/// The kind of every artifact made from an engine model.
const KIND: &str = "engine_dump";

/// The kind of an artifact made from a .usmap file.
const USMAP_KIND: &str = "unreal_mappings";

/// The kind of an artifact made from an object dump of UE4SS.
const OBJECTDUMP_KIND: &str = "unreal_objectdump";

/// The kind of an artifact made from the schemas of a Source 2 game.
const SOURCE2_KIND: &str = "source2_schema";

/// The kind of an artifact made from the global roots of a Source 2 module.
const SOURCE2_ROOTS_KIND: &str = "source2_roots";

/// The kind of an artifact made from the schemas that cs2-dumper writes of one module.
const CS2_DUMPER_KIND: &str = "cs2_dumper_schema";

/// The kind of an artifact made from a plain list of named numbers.
const NAMED_OFFSETS_KIND: &str = "named_offsets";

#[derive(Subcommand)]
pub enum ArtifactCmd {
    /// Store an engine dump, a Roblox place or model, Unreal or IDA mappings, a .jmap file, a
    /// UE4SS object dump, Source 2 schemas, roots, buttons, or interfaces, a Unity bundle or
    /// serialized file, or a plain list of named offsets as an immutable artifact with its
    /// semantic graph. Writes no facts: `dump import` does that.
    Import(Box<ImportArgs>),
    /// List stored artifacts with the latest outcome of their checks. Reads only.
    Status {
        /// Only artifacts of exactly this game.
        #[arg(long)]
        game: Option<String>,
        /// Only artifacts of exactly this module.
        #[arg(long)]
        module: Option<String>,
        #[command(flatten)]
        page: PageArgs,
    },
    /// Show one artifact and a page of one of its lists. Reads only.
    Inspect {
        artifact_id: String,
        #[arg(long, value_enum, default_value = "nodes")]
        section: Section,
        #[command(flatten)]
        page: PageArgs,
    },
}

/// What the artifact is of is only taken from here and from the file, never from the session.
#[derive(Args)]
pub struct ImportArgs {
    /// A JSON or text dump, a .rbxlx, .rbxmx, .rbxl, .rbxm, .usmap, .idmap, or .jmap file, a
    /// UE4SS_ObjectDump.txt, a schemas.json of DumpSource2, or an offsets.json, offsets.hpp,
    /// buttons.json, interfaces.json, or client_dll.json (or that of another module) of
    /// cs2-dumper, a Unity AssetBundle or serialized file (such as sharedassets0.assets or
    /// level0), or an INI or text file of named offsets, of up to 64 MiB. Only this file is read,
    /// not those next to it.
    #[arg(long)]
    file: PathBuf,
    /// What the file is. The buttons.json and interfaces.json of cs2-dumper need it, since nothing
    /// in them tells them apart, and so does a list of named offsets.
    #[arg(long, value_enum, default_value = "auto")]
    format: Format,
    /// What the function addresses of a UE4SS object dump are, since the file does not say so.
    #[arg(long, value_enum, default_value = "auto")]
    ue4ss_address_mode: Ue4ssAddressMode,
    /// What all values of a named-offsets file are, since it does not say so. That format needs
    /// it, and no other one takes it.
    #[arg(long, value_enum)]
    offset_mode: Option<NamedOffsetMode>,
    #[arg(long)]
    game: String,
    /// The module the dump describes, such as `GameAssembly.dll`. A .idmap or .jmap file,
    /// or a UE4SS object dump or Source 2 schemas with offsets or addresses, needs it. It must be
    /// the one that a .jmap file names, if it names one. For Source 2 roots and the files of
    /// cs2-dumper it is the one of the modules in the file that is imported, such as `client.dll`.
    /// A list of named offsets needs it too.
    #[arg(long)]
    module: Option<String>,
    /// SHA-256 of that module. It must be the one the dump names, if it names one. One of
    /// this, --build, and --asset is needed when the dump names none. A .idmap or .jmap file,
    /// Source 2 roots, any file of cs2-dumper, a list of named offsets, or a UE4SS object dump or
    /// Source 2 schemas with offsets or addresses, always need this one, since those are only right
    /// for one module.
    #[arg(long, value_name = "SHA256", value_parser = parse_sha256)]
    binary: Option<String>,
    /// The build as the game names it.
    #[arg(long)]
    build: Option<String>,
    /// The asset the file is of, such as a place ID. A Roblox file needs it, since it does not
    /// say so itself.
    #[arg(long)]
    asset: Option<String>,
    /// The tool that made the dump, when the dump does not say or is wrong.
    #[arg(long)]
    source_tool: Option<String>,
    #[arg(long)]
    source_version: Option<String>,
    /// The commit of that tool.
    #[arg(long)]
    source_commit: Option<String>,
    /// A stored artifact this one was made with. Can be given several times. For a .idmap or
    /// .jmap file or a UE4SS object dump, `schema` is the role of the Unreal mappings of the same
    /// game. For Source 2 roots, it is that of Source 2 schemas of the same game, which can be
    /// stored for another module. For the buttons and interfaces of cs2-dumper, it can also be
    /// that of its schemas, and one for the same module must be for the same binary.
    #[arg(long, value_name = "ROLE=ARTIFACT_ID", value_parser = parse_dependency)]
    depends: Vec<Dependency>,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Format {
    /// A Unity bundle or serialized file if it begins like one, whatever its name is.
    /// A Roblox file, Unreal or IDA mappings, a .jmap file, or a UE4SS object dump if the name is
    /// like that of one or the file begins like one, Source 2 roots if it is named or begins like
    /// those, Source 2 schemas of DumpSource2 or cs2-dumper if it begins like those, and an engine
    /// dump otherwise. The buttons and interfaces of cs2-dumper are refused, since they need their
    /// own format. A list of named offsets is never detected. Whether a Roblox file is binary or XML depends on how it begins, whatever
    /// its name is.
    Auto,
    Engine,
    /// A .rbxlx or .rbxmx file.
    RobloxXml,
    /// A .rbxl or .rbxm file.
    RobloxBinary,
    /// A .usmap file, without compression or with Zstandard. It has types but no offsets, and
    /// does not say which game or build it is of.
    UnrealUsmap,
    /// A .idmap file of Dumper-7. It names addresses of a module but does not say which one, so it
    /// needs --module and --binary. The addresses are not checked.
    UnrealIdamap,
    /// A .jmap file of UE4SS. It names addresses of a module but not its hash, so it needs --module
    /// and --binary. The address of a native function is that of its exec thunk. The addresses
    /// are not checked.
    Ue4ssJmap,
    /// A UE4SS_ObjectDump.txt. It does not say which module it is of, so it needs --module and
    /// --binary if it has offsets or addresses. Property offsets are candidates, and the role of a
    /// function address is not known. See --ue4ss-address-mode.
    Ue4ssObjectdump,
    /// A schemas.json of DumpSource2. It has the schemas of many modules but the hash of none, so
    /// it needs --module and --binary if it has offsets. Those of older games have none.
    Source2Schema,
    /// An offsets.json or offsets.hpp of cs2-dumper. It has the global roots of several modules
    /// but the hash of none, so it needs --module and --binary, and only the roots of that module
    /// are imported. They are not checked.
    Source2Roots,
    /// A client_dll.json of cs2-dumper, or that of another module. It has the offsets of fields but
    /// not their types or sizes, and the name of its module but not the hash, so it needs --module
    /// and --binary.
    #[value(name = "cs2-dumper-schema")]
    Cs2DumperSchema,
    /// The buttons.json of cs2-dumper. Each number is the RVA of the `state` of a button, a u32. It
    /// needs --module and --binary. The addresses are not checked.
    #[value(name = "cs2-dumper-buttons")]
    Cs2DumperButtons,
    /// The interfaces.json of cs2-dumper. Each number is the RVA of the instance that a create
    /// function was resolved to, not that of the function or a vtable. It has several modules, and
    /// only the one of --module is imported. It needs --binary too. The addresses are not checked.
    #[value(name = "cs2-dumper-interfaces")]
    Cs2DumperInterfaces,
    /// An INI or text file with only [sections], comments, and lines like `name = 0x10`,
    /// `name: 16`, or `name 16`. A number without 0x is decimal. It needs --module, --binary, and
    /// --offset-mode. Any other line refuses the file. The values are not checked.
    NamedOffsets,
    /// A Unity AssetBundle or serialized file of Unity 5 or later. It gives the GameObjects and
    /// Transforms in the file with their parents, children, and local transforms, and nothing of
    /// a running game. It needs no --module or --binary. What is in other files is named but not
    /// read.
    UnityAssets,
}

/// What all values of a list of named offsets are.
#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum NamedOffsetMode {
    /// From the base of the --module. Each is a global.
    Rva,
    /// From the start of an object. Each is a member, and no RVA is made of it.
    Offset,
}

impl From<NamedOffsetMode> for OffsetMode {
    fn from(mode: NamedOffsetMode) -> Self {
        match mode {
            NamedOffsetMode::Rva => Self::Rva,
            NamedOffsetMode::Offset => Self::Offset,
        }
    }
}

/// How UE4SS was set when it made an object dump.
#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Ue4ssAddressMode {
    /// Not known. The numbers are kept as they are, and no RVA is guessed.
    Auto,
    /// `UseModuleOffsets = 0`, the default of UE4SS: addresses in the process. Without the image
    /// base they have no RVA.
    Absolute,
    /// `UseModuleOffsets = 1`: offsets from the main executable, which has to be the --module.
    Rva,
}

impl From<Ue4ssAddressMode> for AddressMode {
    fn from(mode: Ue4ssAddressMode) -> Self {
        match mode {
            Ue4ssAddressMode::Auto => Self::Auto,
            Ue4ssAddressMode::Absolute => Self::Absolute,
            Ue4ssAddressMode::Rva => Self::Rva,
        }
    }
}

#[derive(Args)]
pub struct PageArgs {
    /// The `next` of the page before.
    #[arg(long, default_value_t = 0, value_name = "CURSOR")]
    pub(super) after: u64,
    /// Most entries of the page.
    #[arg(long, default_value_t = 50, value_parser = clap::value_parser!(u8).range(1..=200))]
    pub(super) limit: u8,
}

impl PageArgs {
    fn page(&self) -> Page {
        Page {
            after: self.after,
            limit: self.limit.into(),
        }
    }
}

#[derive(Clone, Copy, ValueEnum)]
pub enum Section {
    Nodes,
    Edges,
    Diagnostics,
    Validations,
}

pub(super) fn parse_sha256(text: &str) -> Result<String, String> {
    if text.len() == 64 && text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Ok(text.to_ascii_lowercase());
    }
    Err("pass the full SHA-256 as 64 hex digits".into())
}

fn parse_dependency(text: &str) -> Result<Dependency, String> {
    let (role, id) = text
        .split_once('=')
        .filter(|(role, _)| !role.trim().is_empty())
        .ok_or("write it as ROLE=ARTIFACT_ID, such as base=<artifact id>")?;
    Ok(Dependency {
        role: role.into(),
        artifact_id: parse_sha256(id)?,
    })
}

pub fn run(cmd: ArtifactCmd) -> WbResult<ExitCode> {
    let answer = match cmd {
        ArtifactCmd::Import(args) => import(*args)?,
        ArtifactCmd::Status { game, module, page } => {
            let filter = ArtifactFilter {
                game,
                module,
                ..ArtifactFilter::default()
            };
            status(&filter, page.page())?
        }
        ArtifactCmd::Inspect {
            artifact_id,
            section,
            page,
        } => inspect(&artifact_id.to_ascii_lowercase(), section, page.page())?,
    };
    common::print_json(&answer)?;
    Ok(ExitCode::SUCCESS)
}

fn import(args: ImportArgs) -> WbResult<Value> {
    if args.offset_mode.is_some() && args.format != Format::NamedOffsets {
        return Err(TypedFailure::invalid_argument(
            "--offset-mode is only for a list of named offsets",
            "leave it out, or pass --format named-offsets",
        ));
    }
    let bytes = read_source(&args.file)?;
    let sha256 = sha256_hex(&bytes);
    let size = bytes.len() as u64;
    let name = file_name(&args.file);
    let read = ReadAs {
        format: args.format,
        module: args.module.as_deref(),
        offset_mode: args.offset_mode,
        ue4ss_address_mode: args.ue4ss_address_mode,
    };
    let content = read_content(&read, &args.file, bytes)?;
    if content.needs_asset && args.asset.is_none() {
        return Err(TypedFailure::invalid_argument(
            "a Roblox file does not say which place or model it is",
            "pass --asset with the place ID, the asset ID, or your own name for it",
        ));
    }
    if content.needs_binary && (args.module.is_none() || args.binary.is_none()) {
        return Err(needs_module());
    }

    let identity = ArtifactIdentity {
        kind: content.kind.into(),
        game: args.game,
        module: args.module,
        binary_sha256: binary(args.binary, content.binary_id.as_deref())?,
        build: args.build,
        asset: args.asset,
    };
    if identity.binary_sha256.is_none() && identity.build.is_none() && identity.asset.is_none() {
        return Err(TypedFailure::invalid_argument(
            "nothing says which version of the game the dump is of",
            "pass --build, --binary with the SHA-256 of the module, or --asset",
        ));
    }
    let is_unreal = content.engine == "unreal";
    if is_unreal && (content.needs_binary || content.kind == OBJECTDUMP_KIND) {
        check_schemas(&identity, &args.depends)?;
    } else if content.kind == SOURCE2_ROOTS_KIND {
        check_source2_schemas(&identity, &args.depends)?;
    } else if [Feed::Buttons.kind(), Feed::Interfaces.kind()].contains(&content.kind) {
        check_cs2_schemas(&identity, &args.depends)?;
    }
    let source = ArtifactSource {
        tool: args.source_tool.unwrap_or(content.tool),
        version: args.source_version.unwrap_or(content.version),
        commit: args.source_commit,
        sha256: sha256.clone(),
        name,
        bytes: size,
    };
    let run_id = std::env::var("MAKINGREST_RUN_ID").ok();
    let run_id = run_id.filter(|id| !id.trim().is_empty());
    let (classification, graph) = (content.classification, content.graph);
    let import = ArtifactImport {
        validations: vec![Validation {
            check: classification,
            outcome: Outcome::Passed,
            tool: "makingrest-wb".into(),
            tool_version: common::workbench_version(),
            binary_sha256: identity.binary_sha256.clone(),
            evidence_sha256: Some(sha256),
            detail: Some("what the file contains; not checked against a running game".into()),
            run_id: run_id.clone(),
            session_id: None,
            at: 0,
        }],
        identity,
        source,
        adapter: content.adapter,
        context: ImportContext {
            run_id,
            ..ImportContext::default()
        },
        dependencies: args.depends,
        nodes: graph.nodes,
        edges: graph.edges,
        diagnostics: graph.diagnostics,
    };

    // Only now, so that a refused dump makes no DB.
    let stored = common::open_db()?.registry_import(&import)?;
    Ok(json!({
        "ok": true,
        "artifact_id": stored.artifact_id,
        "graph_id": stored.graph_id,
        "created": stored.created,
        "classification": classification,
        "engine": content.engine,
        "identity": import.identity,
        "source": import.source,
        "adapter": import.adapter,
        "node_count": import.nodes.len(),
        "edge_count": import.edges.len(),
        "diagnostic_count": import.diagnostics.len(),
    }))
}

fn file_name(file: &Path) -> String {
    let name = file.file_name().unwrap_or_default();
    name.to_string_lossy().into_owned()
}

/// How a file is to be read.
pub(super) struct ReadAs<'a> {
    pub format: Format,
    pub module: Option<&'a str>,
    pub offset_mode: Option<NamedOffsetMode>,
    pub ue4ss_address_mode: Ue4ssAddressMode,
}

/// Reads `bytes`, the content of `file`. Nothing is stored.
pub(super) fn read_content(read: &ReadAs<'_>, file: &Path, bytes: Vec<u8>) -> WbResult<Content> {
    let name = file_name(file);
    let mode = read.ue4ss_address_mode;
    let content = match read.format {
        Format::UnrealUsmap => usmap_content(&bytes)?,
        Format::UnrealIdamap => idamap_content(&bytes)?,
        Format::Ue4ssJmap => jmap_content(&bytes, read.module)?,
        Format::Ue4ssObjectdump => objectdump_content(&bytes, mode)?,
        Format::Source2Schema => source2_content(&bytes)?,
        Format::Source2Roots => source2_roots_content(&bytes, read.module)?,
        Format::Cs2DumperSchema => cs2_dumper_content(&bytes, read.module)?,
        Format::Cs2DumperButtons => cs2_dumper_flat_content(&bytes, read.module, Feed::Buttons)?,
        Format::Cs2DumperInterfaces => {
            cs2_dumper_flat_content(&bytes, read.module, Feed::Interfaces)?
        }
        Format::NamedOffsets => named_offsets_content(&bytes, read.module, read.offset_mode)?,
        Format::UnityAssets => unity_content(&bytes)?,
        Format::Auto if unity_assets::is_bundle(&bytes) => unity_content(&bytes)?,
        Format::Auto if unity_assets::is_serialized_file(&bytes) => unity_content(&bytes)?,
        Format::Auto if usmap::is_usmap(&bytes) => usmap_content(&bytes)?,
        Format::Auto if idamap::is_idamap(&bytes) => idamap_content(&bytes)?,
        Format::Auto if jmap::is_jmap(&bytes) => jmap_content(&bytes, read.module)?,
        Format::Auto if objectdump::is_objectdump(&bytes) => objectdump_content(&bytes, mode)?,
        Format::Auto if source2::is_source2(&bytes) => source2_content(&bytes)?,
        Format::Auto if source2_roots::is_source2_roots(&bytes) => {
            source2_roots_content(&bytes, read.module)?
        }
        Format::Auto if cs2_dumper::is_cs2_dumper_schema(&bytes) => {
            cs2_dumper_content(&bytes, read.module)?
        }
        Format::Auto if roblox::is_binary(&bytes) => roblox_binary(&name, &bytes)?,
        Format::Auto if has_extension(&name, &["usmap"]) => usmap_content(&bytes)?,
        Format::Auto if has_extension(&name, &["idmap"]) => idamap_content(&bytes)?,
        Format::Auto if has_extension(&name, &["jmap"]) => jmap_content(&bytes, read.module)?,
        Format::Auto if objectdump::is_objectdump_name(&name) => objectdump_content(&bytes, mode)?,
        Format::Auto if source2_roots::is_source2_roots_name(&name) => {
            source2_roots_content(&bytes, read.module)?
        }
        Format::Auto if cs2_dumper::is_cs2_dumper_flat(&bytes) => {
            return Err(TypedFailure::invalid_argument(
                "the file has a number for each name of a module, but does not say what they are",
                "pass --format cs2-dumper-buttons for a buttons.json, or cs2-dumper-interfaces for an interfaces.json",
            ));
        }
        Format::Auto if is_roblox(&name, &bytes) => roblox_xml(file, &name, bytes)?,
        Format::RobloxXml => roblox_xml(file, &name, bytes)?,
        Format::RobloxBinary => roblox_binary(&name, &bytes)?,
        Format::Auto | Format::Engine => engine_content(parse(file, &name, bytes)?)?,
    };
    if mode != Ue4ssAddressMode::Auto && content.kind != OBJECTDUMP_KIND {
        return Err(TypedFailure::invalid_argument(
            "--ue4ss-address-mode is only for an object dump of UE4SS",
            "leave it out, or pass --format ue4ss-objectdump",
        ));
    }
    Ok(content)
}

fn needs_module() -> TypedFailure {
    TypedFailure::invalid_argument(
        "the file does not say exactly which module its addresses are of",
        "pass both --module and --binary with the SHA-256 of the module that was dumped",
    )
}

/// What a format gives for the import.
pub(super) struct Content {
    pub(super) kind: &'static str,
    engine: Value,
    pub(super) binary_id: Option<String>,
    tool: String,
    version: String,
    needs_asset: bool,
    /// Whether it only means something for one known module.
    needs_binary: bool,
    classification: Check,
    adapter: Adapter,
    pub(super) graph: Projection,
}

fn engine_content(model: EngineModel) -> WbResult<Content> {
    let (tool, version) = match model.source.rsplit_once('@') {
        Some((tool, version)) => (tool, version),
        None => (model.source.as_str(), "unknown"),
    };
    Ok(Content {
        kind: KIND,
        engine: json!(model.engine),
        tool: tool.into(),
        version: version.into(),
        needs_asset: false,
        needs_binary: false,
        classification: if has_layout(&model) {
            Check::GeneratedLayout
        } else {
            Check::ImportedCandidate
        },
        adapter: registry::adapter(),
        graph: registry::project(&model)?,
        binary_id: model.binary_id,
    })
}

/// Whether the name ends in one of these, in any case.
fn has_extension(name: &str, extensions: &[&str]) -> bool {
    Path::new(name)
        .extension()
        .and_then(|found| found.to_str())
        .is_some_and(|found| extensions.iter().any(|one| found.eq_ignore_ascii_case(one)))
}

/// Whether a file that does not begin as a binary one is still one of Roblox.
fn is_roblox(name: &str, bytes: &[u8]) -> bool {
    has_extension(name, &["rbxlx", "rbxmx", "rbxl", "rbxm"]) || roblox::is_xml(bytes)
}

fn roblox_xml(file: &Path, name: &str, bytes: Vec<u8>) -> WbResult<Content> {
    let invalid = |why: &str, fix: &str| {
        let message = format!("{} {why}", file.display());
        TypedFailure::new("RobloxXmlInvalid", message, fix)
    };
    if roblox::is_binary(&bytes) {
        return Err(invalid(
            "is a binary Roblox file",
            "pass --format roblox-binary or auto",
        ));
    }
    let text = String::from_utf8(bytes).map_err(|_| {
        invalid(
            "is not UTF-8 text",
            "save the place or model again as .rbxlx or .rbxmx",
        )
    })?;
    let found = roblox::parse_xml(&text)?;
    Ok(roblox_content(name, found, roblox::adapter()))
}

fn roblox_binary(name: &str, bytes: &[u8]) -> WbResult<Content> {
    let found = roblox::parse_binary(bytes)?;
    Ok(roblox_content(name, found, roblox::binary_adapter()))
}

fn roblox_content(name: &str, found: RobloxFile, adapter: Adapter) -> Content {
    let is_place = has_extension(name, &["rbxlx", "rbxl"])
        || (found.has_workspace && !has_extension(name, &["rbxmx", "rbxm"]));
    Content {
        kind: if is_place {
            "roblox_place"
        } else {
            "roblox_model"
        },
        engine: json!("roblox"),
        binary_id: None,
        // The file names its format, not the program that wrote it.
        tool: adapter.name.clone(),
        version: found.version,
        needs_asset: true,
        needs_binary: false,
        classification: Check::AssetTopology,
        adapter,
        graph: found.graph,
    }
}

fn unity_content(bytes: &[u8]) -> WbResult<Content> {
    let found = unity_decoder::decode(bytes)?;
    Ok(Content {
        kind: if found.is_bundle {
            "unity_bundle"
        } else {
            "unity_serialized_file"
        },
        engine: json!("unity"),
        binary_id: None,
        // The file names the version of Unity, not the program that wrote it.
        tool: found.adapter.name.clone(),
        version: found.version.unwrap_or_else(|| "unknown".into()),
        needs_asset: false,
        needs_binary: false,
        classification: Check::AssetTopology,
        adapter: found.adapter,
        graph: found.graph,
    })
}

fn usmap_content(bytes: &[u8]) -> WbResult<Content> {
    let found = usmap::parse(bytes)?;
    let adapter = usmap::adapter();
    Ok(Content {
        kind: USMAP_KIND,
        engine: json!("unreal"),
        binary_id: None,
        // The file names its format, not the program that wrote it.
        tool: adapter.name.clone(),
        version: found.version,
        needs_asset: false,
        needs_binary: false,
        // There are no offsets in it, so it is never a layout.
        classification: Check::ImportedCandidate,
        adapter,
        graph: found.graph,
    })
}

fn idamap_content(bytes: &[u8]) -> WbResult<Content> {
    let found = idamap::parse(bytes)?;
    let adapter = idamap::adapter();
    Ok(Content {
        kind: "unreal_idamap",
        engine: json!("unreal"),
        binary_id: None,
        // The file names its format, not the program that wrote it.
        tool: adapter.name.clone(),
        version: found.version,
        needs_asset: false,
        needs_binary: true,
        // Nothing has compared the addresses with the module.
        classification: Check::ImportedCandidate,
        adapter,
        graph: found.graph,
    })
}

/// Fails if the file says that it is of another module than the one given.
fn jmap_content(bytes: &[u8], module: Option<&str>) -> WbResult<Content> {
    let found = jmap::parse(bytes)?;
    if let (Some(given), Some(in_file)) = (module, &found.module)
        && !given.eq_ignore_ascii_case(in_file)
    {
        return Err(TypedFailure::new(
            "ArtifactModuleConflict",
            "the file is of another module than the one given",
            "pass the module that the file names as its source, with its SHA-256",
        ));
    }
    let adapter = jmap::adapter();
    Ok(Content {
        kind: "unreal_jmap",
        engine: json!("unreal"),
        binary_id: None,
        tool: found.tool.unwrap_or_else(|| adapter.name.clone()),
        // The file names its tool without a version.
        version: "unknown".into(),
        needs_asset: false,
        needs_binary: true,
        // Nothing has compared the addresses with the module.
        classification: Check::ImportedCandidate,
        adapter,
        graph: found.graph,
    })
}

fn objectdump_content(bytes: &[u8], mode: Ue4ssAddressMode) -> WbResult<Content> {
    let found = objectdump::parse(bytes, mode.into())?;
    let adapter = objectdump::adapter();
    Ok(Content {
        kind: OBJECTDUMP_KIND,
        engine: json!("unreal"),
        binary_id: None,
        tool: "UE4SS".into(),
        // The file does not name its tool or version.
        version: "unknown".into(),
        needs_asset: false,
        needs_binary: found.has_layout,
        // Nothing has compared the offsets and addresses with the module.
        classification: Check::ImportedCandidate,
        adapter,
        graph: found.graph,
    })
}

fn source2_content(bytes: &[u8]) -> WbResult<Content> {
    let found = source2::parse(bytes)?;
    let adapter = source2::adapter();
    Ok(Content {
        kind: SOURCE2_KIND,
        engine: json!("source2"),
        binary_id: None,
        tool: if found.is_dumpsource2 {
            "DumpSource2".into()
        } else {
            adapter.name.clone()
        },
        // The file has the revision of the game, but no version of the tool.
        version: "unknown".into(),
        needs_asset: false,
        needs_binary: found.has_layout,
        classification: if found.has_layout {
            Check::GeneratedLayout
        } else {
            Check::ImportedCandidate
        },
        adapter,
        graph: found.graph,
    })
}

fn source2_roots_content(bytes: &[u8], module: Option<&str>) -> WbResult<Content> {
    let found = source2_roots::parse(bytes, module.ok_or_else(needs_module)?)?;
    let adapter = source2_roots::adapter();
    Ok(Content {
        kind: SOURCE2_ROOTS_KIND,
        engine: json!("source2"),
        binary_id: None,
        tool: if found.is_cs2_dumper {
            "cs2-dumper".into()
        } else {
            adapter.name.clone()
        },
        // The file has the time it was made, but no version of the tool.
        version: "unknown".into(),
        needs_asset: false,
        needs_binary: true,
        // Nothing has compared the addresses with the module.
        classification: Check::ImportedCandidate,
        adapter,
        graph: found.graph,
    })
}

fn cs2_dumper_content(bytes: &[u8], module: Option<&str>) -> WbResult<Content> {
    let graph = cs2_dumper::parse(bytes, module.ok_or_else(needs_module)?)?;
    let adapter = cs2_dumper::adapter();
    Ok(Content {
        kind: CS2_DUMPER_KIND,
        engine: json!("source2"),
        binary_id: None,
        // The file does not name its tool or version.
        tool: adapter.name.clone(),
        version: "unknown".into(),
        needs_asset: false,
        needs_binary: true,
        classification: Check::GeneratedLayout,
        adapter,
        graph,
    })
}

fn cs2_dumper_flat_content(bytes: &[u8], module: Option<&str>, feed: Feed) -> WbResult<Content> {
    let graph = cs2_dumper::parse_flat(bytes, module.ok_or_else(needs_module)?, feed)?;
    let adapter = feed.adapter();
    Ok(Content {
        kind: feed.kind(),
        engine: json!("source2"),
        binary_id: None,
        // The file does not name its tool or version.
        tool: adapter.name.clone(),
        version: "unknown".into(),
        needs_asset: false,
        needs_binary: true,
        // Nothing has compared the addresses with the module.
        classification: Check::ImportedCandidate,
        adapter,
        graph,
    })
}

fn named_offsets_content(
    bytes: &[u8],
    module: Option<&str>,
    mode: Option<NamedOffsetMode>,
) -> WbResult<Content> {
    let mode = mode.ok_or_else(|| {
        TypedFailure::invalid_argument(
            "the file does not say what its values are",
            "pass --offset-mode rva if they are from the base of the module, or offset if they are from the start of an object",
        )
    })?;
    let graph = named_offsets::parse(bytes, module.ok_or_else(needs_module)?, mode.into())?;
    Ok(Content {
        kind: NAMED_OFFSETS_KIND,
        engine: json!("unknown"),
        binary_id: None,
        // The file does not name its tool or version.
        tool: "named-text".into(),
        version: "unknown".into(),
        needs_asset: false,
        needs_binary: true,
        // Nothing has compared the values with the module.
        classification: Check::ImportedCandidate,
        adapter: named_offsets::adapter(),
        graph,
    })
}

/// What each stored `schema` is of. One that is not stored is left to the import, which refuses
/// it.
fn schemas(depends: &[Dependency]) -> WbResult<Vec<ArtifactIdentity>> {
    let mut schemas = depends.iter().filter(|one| one.role == "schema").peekable();
    if schemas.peek().is_none() {
        return Ok(Vec::new());
    }
    let Some(db) = BinaryDb::open_read_only(&common::db_path())? else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for schema in schemas {
        if let Some(found) = db.registry_artifact(&schema.artifact_id)? {
            out.push(found.status.artifact.identity);
        }
    }
    Ok(out)
}

/// Fails if a `schema` is not one of Source 2, or is of another game. The schemas of a game are of
/// many modules and stored for one of them, so that one and its hash can be others.
fn check_source2_schemas(identity: &ArtifactIdentity, depends: &[Dependency]) -> WbResult<()> {
    let is_right =
        |found: &ArtifactIdentity| found.kind == SOURCE2_KIND && found.game == identity.game;
    if schemas(depends)?.iter().all(is_right) {
        return Ok(());
    }
    Err(TypedFailure::invalid_argument(
        "the schema is not one of Source 2 schemas of this game",
        "pass the id of an imported schemas.json of this game, or another role",
    ))
}

/// Fails if a `schema` is not one of DumpSource2 or cs2-dumper, is of another game, or is of the
/// same module but not surely of the same binary.
fn check_cs2_schemas(identity: &ArtifactIdentity, depends: &[Dependency]) -> WbResult<()> {
    let name = |one: &ArtifactIdentity| one.module.as_ref().map(|one| one.to_ascii_lowercase());
    for found in schemas(depends)? {
        let is_schema = [SOURCE2_KIND, CS2_DUMPER_KIND].contains(&&*found.kind);
        if !is_schema || found.game != identity.game {
            return Err(TypedFailure::invalid_argument(
                "the schema is not one of Source 2 schemas of this game",
                "pass the id of an imported schemas.json or client_dll.json of this game, or another role",
            ));
        }
        if name(&found) == name(identity) && found.binary_sha256 != identity.binary_sha256 {
            return Err(TypedFailure::new(
                "ArtifactBinaryConflict",
                "the schema is of the same module as this file, but not of the same binary",
                "pass the schema artifact of the same binary",
            ));
        }
    }
    Ok(())
}

/// Fails if a `schema` is not one of Unreal mappings, or is of another game or binary.
fn check_schemas(identity: &ArtifactIdentity, depends: &[Dependency]) -> WbResult<()> {
    for found in schemas(depends)? {
        if found.kind != USMAP_KIND || found.game != identity.game {
            return Err(TypedFailure::invalid_argument(
                "the schema is not one of Unreal mappings of this game",
                "pass the id of an imported .usmap file of this game, or another role",
            ));
        }
        if found.binary_sha256.is_some() && found.binary_sha256 != identity.binary_sha256 {
            return Err(TypedFailure::new(
                "ArtifactBinaryConflict",
                "the schema is of another binary than this file",
                "pass the .usmap artifact of the same binary",
            ));
        }
    }
    Ok(())
}

/// Reads the file once, and never more of it than the limit and one byte.
pub(super) fn read_source(file: &Path) -> WbResult<Vec<u8>> {
    let mut bytes = Vec::new();
    std::fs::File::open(file)
        .and_then(|source| source.take(MAX_SOURCE_BYTES + 1).read_to_end(&mut bytes))
        .map_err(|e| {
            TypedFailure::new(
                "FileReadFailed",
                format!("could not read {}: {e}", file.display()),
                "pass the path of a readable file",
            )
        })?;
    if bytes.len() as u64 > MAX_SOURCE_BYTES {
        return Err(TypedFailure::new(
            "FileTooLarge",
            format!(
                "{} is larger than the limit of {MAX_SOURCE_BYTES} bytes",
                file.display()
            ),
            "import a dump of fewer types, a smaller Unity bundle, or a part of the Roblox place saved as a model",
        ));
    }
    Ok(bytes)
}

/// Makes the model from `bytes` alone, since the artifact has the hash of nothing else.
fn parse(file: &Path, name: &str, bytes: Vec<u8>) -> WbResult<EngineModel> {
    let invalid = |why: &str, fix: &str| {
        let message = format!("{} {why}", file.display());
        TypedFailure::new("DumpImportInvalid", message, fix)
    };
    // The layout of an assembly depends on the assemblies next to it.
    if bytes.starts_with(b"MZ") {
        return Err(invalid(
            "is a program or assembly, not a dump",
            "pass a JSON or text dump; `makingrest-wb dump import` reads managed assemblies",
        ));
    }
    let text = String::from_utf8(bytes).map_err(|_| {
        invalid(
            "is not UTF-8 text",
            "pass a JSON or text dump produced by an engine dumper",
        )
    })?;
    if name.eq_ignore_ascii_case("script.json") && text.contains("\"ScriptMethod\"") {
        return Err(invalid(
            "has no fields; those are in the dump.cs of the same Il2CppDumper run",
            "import that dump.cs",
        ));
    }
    // The IL2CPP adapter also reads files next to the path. Nothing can be inside a file, so
    // with this path it finds none, and the name is still the one the adapter is chosen by.
    adapters::detect(&file.join(name), &text)
}

/// The module's hash, from the argument or the dump. They must not differ.
pub(super) fn binary(given: Option<String>, in_dump: Option<&str>) -> WbResult<Option<String>> {
    let Some(in_dump) = in_dump else {
        return Ok(given);
    };
    let in_dump = parse_sha256(in_dump).map_err(|_| {
        TypedFailure::new(
            "DumpImportInvalid",
            "the `binary_id` of the dump is not a SHA-256",
            "make the dump again with the SHA-256 of the module as its `binary_id`, or without one",
        )
    })?;
    match given {
        Some(given) if given != in_dump => Err(TypedFailure::new(
            "ArtifactBinaryConflict",
            format!("the dump is of binary {in_dump}, not of {given}"),
            "pass the dump of this binary, or the SHA-256 of the module the dump was made from",
        )),
        _ => Ok(Some(in_dump)),
    }
}

/// Whether the model says where anything is. Adapters give a field without a known place the
/// offset 0 and low confidence.
fn has_layout(model: &EngineModel) -> bool {
    model.classes.iter().any(|class| {
        class.size.is_some()
            || class.methods.iter().any(|method| method.rva.is_some())
            || class.fields.iter().any(|field| {
                field.offset != 0
                    || field.confidence != Confidence::Low
                    || field.static_address.is_some()
                    || field.static_path.is_some()
            })
    })
}

fn status(filter: &ArtifactFilter, page: Page) -> WbResult<Value> {
    let found = match BinaryDb::open_read_only(&common::db_path())? {
        Some(db) => db.registry_status(filter, page)?,
        None => Paged {
            items: Vec::new(),
            next: None,
        },
    };
    Ok(json!({"ok": true, "artifacts": found.items, "next": found.next}))
}

fn inspect(id: &str, section: Section, page: Page) -> WbResult<Value> {
    let not_found = || {
        TypedFailure::new(
            "RegistryArtifactNotFound",
            "no artifact with this id is stored",
            "list the stored ones with `makingrest-wb artifact status`",
        )
    };
    let db = BinaryDb::open_read_only(&common::db_path())?.ok_or_else(not_found)?;
    let detail = db.registry_artifact(id)?.ok_or_else(not_found)?;
    let (name, (items, next)) = match section {
        Section::Nodes => (
            "nodes",
            encoded(db.registry_nodes(id, &NodeFilter::default(), page)?)?,
        ),
        Section::Edges => (
            "edges",
            encoded(db.registry_edges(id, &EdgeFilter::default(), page)?)?,
        ),
        Section::Validations => ("validations", encoded(db.registry_validations(id, page)?)?),
        Section::Diagnostics => {
            let all: Vec<Value> = (1u64..)
                .zip(&detail.diagnostics)
                .map(|(at, one)| json!({"position": at, "diagnostic": one}))
                .collect();
            let start = usize::try_from(page.after).unwrap_or(usize::MAX);
            let start = start.min(all.len());
            let end = all.len().min(start + page.limit);
            let next = (end < all.len()).then_some(end as u64);
            ("diagnostics", (json!(all[start..end]), next))
        }
    };
    Ok(json!({
        "ok": true,
        "status": detail.status,
        "dependencies": detail.dependencies,
        "section": name,
        "items": items,
        "next": next,
    }))
}

fn encoded<T: Serialize>(page: Paged<T>) -> WbResult<(Value, Option<u64>)> {
    let items = serde_json::to_value(page.items).map_err(|e| {
        TypedFailure::new(
            "EncodeFailed",
            format!("could not encode output: {e}"),
            "report this as a bug",
        )
    })?;
    Ok((items, page.next))
}
