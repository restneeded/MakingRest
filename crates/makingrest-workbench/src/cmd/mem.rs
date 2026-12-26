//! `makingrest-wb mem ...`

use crate::cmd::layout::Layouts;
use crate::common;
use crate::envelope::ErrorEnvelope;
use clap::{Args, Subcommand};
use makingrest_access::roots::{MemoryAccess, module_at};
use makingrest_access::{DiffFilter, Snapshot, decode, parse_path_offsets};
use makingrest_static::signature::find_all;
use makingrest_target::PinnedProcess;
use makingrest_wbcore::address::AddressRef;
use makingrest_wbcore::ids::{ValueType, parse_u64_any};
use makingrest_wbcore::{TypedFailure, WbResult, now_ms};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Args, Clone, Debug, Default)]
pub struct TargetArgs {
    #[arg(long)]
    pub pid: Option<u32>,
    /// Use the pid from the session file.
    #[arg(long)]
    pub session: bool,
    /// `auto`, `process`, `ce`, `driver`, or `dma`.
    #[arg(long, default_value = "auto")]
    pub root: String,
    /// MemProcFS mount root for `--root dma`.
    #[arg(long)]
    pub dma_root: Option<PathBuf>,
}

impl TargetArgs {
    fn open(&self) -> WbResult<(u32, Box<dyn MemoryAccess>)> {
        let pid = common::resolve_pid(self.pid, self.session)?;
        let root = common::open_root(&self.root, pid, self.dma_root.as_deref())?;
        Ok((pid, root))
    }
}

#[derive(Subcommand)]
pub enum MemCmd {
    /// Read and decode a typed value.
    Read(MemReadArgs),
    /// Write a typed value and read it back.
    Write(MemWriteArgs),
    /// List virtual memory regions.
    Regions(TargetArgs),
    /// List loaded modules.
    Modules(TargetArgs),
    /// Follow a pointer chain and read the final value.
    Ptr(MemPtrArgs),
    /// Read a struct from a layout string or the binary DB.
    Struct(MemStructArgs),
    /// Scan for a typed value.
    Scan(MemScanArgs),
    /// Capture a snapshot of readable regions.
    Snap(MemSnapArgs),
    /// Diff two snapshots.
    Diff(MemDiffArgs),
    /// Trace the writer of an address with a CE hardware watchpoint.
    TraceWriter(MemTraceArgs),
}

#[derive(Args)]
pub struct MemReadArgs {
    #[command(flatten)]
    pub target: TargetArgs,
    #[arg(long)]
    pub module: Option<String>,
    #[arg(long)]
    pub rva: Option<String>,
    #[arg(long)]
    pub addr: Option<String>,
    #[arg(long = "type", default_value = "u32")]
    pub ty: String,
    #[arg(long, default_value_t = 256)]
    pub len: usize,
}

#[derive(Args)]
pub struct MemWriteArgs {
    #[command(flatten)]
    pub target: TargetArgs,
    #[arg(long)]
    pub module: Option<String>,
    #[arg(long)]
    pub rva: Option<String>,
    #[arg(long)]
    pub addr: Option<String>,
    #[arg(long = "type", default_value = "u32")]
    pub ty: String,
    #[arg(long)]
    pub value: String,
}

#[derive(Args)]
pub struct MemPtrArgs {
    #[command(flatten)]
    pub target: TargetArgs,
    /// `module+0xRVA` or an absolute `0xADDRESS` for the pointer slot.
    #[arg(long)]
    pub base: String,
    /// Comma-separated offsets, e.g. `0x10,0x18`.
    #[arg(long, default_value = "")]
    pub offsets: String,
    #[arg(long = "type", default_value = "u32")]
    pub ty: String,
    #[arg(long)]
    module: Option<String>,
    #[arg(long, default_value_t = 256)]
    pub len: usize,
}

#[derive(Args)]
pub struct MemStructArgs {
    #[command(flatten)]
    pub target: TargetArgs,
    /// `name=offset:type,...`, e.g. `health=0x4:u32,speed=0x8:f32`.
    #[arg(long)]
    pub layout: Option<String>,
    /// Class name from the binary DB (`Class::field` facts).
    #[arg(long = "struct")]
    pub struct_name: Option<String>,
    /// Base as `module+0xRVA` or `0xADDRESS`.
    #[arg(long)]
    pub ptr: Option<String>,
    #[arg(long)]
    pub module: Option<String>,
    #[arg(long)]
    pub rva: Option<String>,
    #[arg(long)]
    pub addr: Option<String>,
}

#[derive(Args)]
pub struct MemScanArgs {
    #[command(flatten)]
    pub target: TargetArgs,
    #[arg(long)]
    pub value: String,
    #[arg(long = "type", default_value = "u32")]
    pub ty: String,
    #[arg(long)]
    pub module: Option<String>,
    #[arg(long, default_value_t = 64)]
    pub max: usize,
    #[arg(long, default_value_t = 512 * 1024 * 1024)]
    pub max_bytes: u64,
    #[arg(long)]
    pub alignment: Option<u64>,
}

#[derive(Args)]
pub struct MemSnapArgs {
    #[command(flatten)]
    pub target: TargetArgs,
    #[arg(long)]
    pub tag: String,
    #[arg(long)]
    pub module: Option<String>,
    #[arg(long, default_value_t = 16 * 1024 * 1024)]
    pub max_region_bytes: usize,
    #[arg(long, default_value_t = 256 * 1024 * 1024)]
    pub max_total_bytes: usize,
}

#[derive(Args)]
pub struct MemDiffArgs {
    #[arg(long)]
    pub before: String,
    #[arg(long)]
    pub after: String,
    #[arg(long)]
    pub module: Option<String>,
    #[arg(long, default_value_t = 1)]
    pub int_delta_min: u64,
    #[arg(long, default_value_t = 0.0001)]
    pub float_eps: f32,
    #[arg(long)]
    pub no_pointers: bool,
    #[arg(long, default_value_t = 256)]
    pub max: usize,
}

#[derive(Args)]
pub struct MemTraceArgs {
    #[command(flatten)]
    pub target: TargetArgs,
    #[arg(long)]
    pub module: Option<String>,
    #[arg(long)]
    pub rva: Option<String>,
    #[arg(long)]
    pub addr: Option<String>,
    #[arg(long, default_value_t = 4)]
    pub size: u32,
}

pub fn run(cmd: MemCmd) -> Result<ExitCode, TypedFailure> {
    match cmd {
        MemCmd::Read(args) => read(args),
        MemCmd::Write(args) => write(args),
        MemCmd::Regions(target) => regions(target),
        MemCmd::Modules(target) => modules(target),
        MemCmd::Ptr(args) => ptr(args),
        MemCmd::Struct(args) => read_struct(args),
        MemCmd::Scan(args) => scan(args),
        MemCmd::Snap(args) => snap(args),
        MemCmd::Diff(args) => diff(args),
        MemCmd::TraceWriter(args) => trace_writer(args),
    }
}

fn parse_type(text: &str) -> WbResult<ValueType> {
    text.parse::<ValueType>().map_err(|e| {
        TypedFailure::invalid_argument(
            e,
            "use u8..u64, i8..i64, f32, f64, bool, ptr, bytes, cstr, or wstr",
        )
    })
}

fn parse_num(text: &str) -> WbResult<u64> {
    parse_u64_any(text)
        .map_err(|e| TypedFailure::invalid_argument(e, "write numbers as 0xHEX or decimal"))
}

fn resolve_from_args(
    root: &dyn MemoryAccess,
    module: Option<&str>,
    rva: Option<&str>,
    addr: Option<&str>,
) -> WbResult<(u64, AddressRef)> {
    let rva = match rva {
        Some(t) => Some(parse_num(t)?),
        None => None,
    };
    let addr = match addr {
        Some(t) => Some(parse_num(t)?),
        None => None,
    };
    common::resolve_address(root, module, rva, addr)
}

fn root_and_binary(
    pid: u32,
    root: &dyn MemoryAccess,
    va: u64,
    session: Option<&makingrest_wbcore::WorkbenchSession>,
) -> (Option<makingrest_access::ModuleInfo>, Option<String>) {
    let module = root
        .modules()
        .ok()
        .and_then(|ms| module_at(&ms, va).cloned());
    let binary_id = module
        .as_ref()
        .and_then(|m| common::module_binary_id(&m.path))
        .or_else(|| session.and_then(|s| s.binary.as_ref().map(|b| b.sha256.clone())))
        .or_else(|| {
            let _ = pid;
            None
        });
    (module, binary_id)
}

fn read(args: MemReadArgs) -> Result<ExitCode, TypedFailure> {
    let (_pid, root) = args.target.open()?;
    let ty = parse_type(&args.ty)?;
    let (va, reference) = resolve_from_args(
        root.as_ref(),
        args.module.as_deref(),
        args.rva.as_deref(),
        args.addr.as_deref(),
    )?;
    let session = common::load_session().ok().flatten();
    let (decoded, raw, region, module) =
        makingrest_access::read_value_at(root.as_ref(), va, ty, args.len)?;
    let binary_id = module
        .as_ref()
        .and_then(|m| common::module_binary_id(&m.path))
        .or_else(|| session.and_then(|s| s.binary.map(|b| b.sha256)));
    let finding = common::record_discovery(
        binary_id.as_deref(),
        "finding",
        &reference.to_string(),
        json!({
            "value": decoded.value,
            "type": ty.to_string(),
            "display": decoded.display,
            "address": format!("0x{va:x}"),
        }),
        Some(format!("mem read of {decoded:?}")),
    )?;
    common::print_json(&json!({
        "ok": true,
        "pid": root.info().pid,
        "root": root.info(),
        "address": format!("0x{va:x}"),
        "address_ref": reference,
        "type": ty.to_string(),
        "value": decoded.value,
        "display": decoded.display,
        "raw_hex": makingrest_wbcore::ids::hex(&raw),
        "bytes": raw.len(),
        "region": region,
        "module": module.map(|m| json!({"name": m.name, "base": format!("0x{:x}", m.base), "rva": format!("0x{:x}", va.saturating_sub(m.base)), "path": m.path})),
        "binary_sha256": binary_id,
        "fact_id": finding,
        "source": common::source(&common::command_line()),
    }))?;
    Ok(ExitCode::SUCCESS)
}

fn write(args: MemWriteArgs) -> Result<ExitCode, TypedFailure> {
    let (_pid, root) = args.target.open()?;
    let ty = parse_type(&args.ty)?;
    let (va, reference) = resolve_from_args(
        root.as_ref(),
        args.module.as_deref(),
        args.rva.as_deref(),
        args.addr.as_deref(),
    )?;
    let written = makingrest_access::write_at(root.as_ref(), va, ty, &args.value)?;
    let raw = root.read_exact(va, written)?;
    let decoded = decode(ty, &raw)?;
    let session = common::load_session().ok().flatten();
    let (_module, binary_id) = root_and_binary(0, root.as_ref(), va, session.as_ref());
    let finding = common::record_discovery(
        binary_id.as_deref(),
        "finding",
        &reference.to_string(),
        json!({"value": decoded.value, "type": ty.to_string(), "written": written}),
        Some(format!("mem write of {}", args.value)),
    )?;
    common::print_json(&json!({
        "ok": true,
        "address": format!("0x{va:x}"),
        "address_ref": reference,
        "written": written,
        "readback": {
            "value": decoded.value,
            "display": decoded.display,
            "raw_hex": makingrest_wbcore::ids::hex(&raw),
        },
        "fact_id": finding,
    }))?;
    Ok(ExitCode::SUCCESS)
}

fn regions(target: TargetArgs) -> Result<ExitCode, TypedFailure> {
    let (pid, root) = target.open()?;
    let regions = root.regions()?;
    common::print_json(&json!({
        "ok": true,
        "pid": pid,
        "root": root.info(),
        "count": regions.len(),
        "regions": regions,
    }))?;
    Ok(ExitCode::SUCCESS)
}

fn modules(target: TargetArgs) -> Result<ExitCode, TypedFailure> {
    let (pid, root) = target.open()?;
    let modules = root.modules()?;
    common::print_json(&json!({
        "ok": true,
        "pid": pid,
        "root": root.info(),
        "count": modules.len(),
        "modules": modules,
    }))?;
    Ok(ExitCode::SUCCESS)
}

fn read_u64(root: &dyn MemoryAccess, addr: u64) -> WbResult<u64> {
    let bytes = root.read_exact(addr, 8)?;
    Ok(u64::from_le_bytes(bytes.try_into().unwrap()))
}

fn ptr(args: MemPtrArgs) -> Result<ExitCode, TypedFailure> {
    let (_pid, root) = args.target.open()?;
    let ty = parse_type(&args.ty)?;
    let offsets = parse_path_offsets(&args.offsets)?;
    let base_ref = AddressRef::parse_loose(&args.base, args.module.as_deref()).map_err(|e| {
        TypedFailure::invalid_argument(e, "write the base as module+0xRVA or 0xADDRESS")
    })?;
    let base_va = makingrest_access::roots::resolve_address(root.as_ref(), &base_ref)?;
    let mut steps = Vec::new();
    let value_va = if offsets.is_empty() {
        base_va
    } else {
        let mut current = read_u64(root.as_ref(), base_va).map_err(|e| {
            TypedFailure::new(
                "PointerUnreadable",
                format!("pointer at 0x{base_va:x} could not be read: {}", e.message),
                "re-check the base address; a null or unmapped base stops the chain",
            )
        })?;
        steps.push(json!({"step": 0, "address": format!("0x{base_va:x}"), "pointer": format!("0x{current:x}")}));
        if current == 0 {
            return Err(TypedFailure::pointer_unreadable(0, base_va, "null pointer"));
        }
        let mut final_va = 0u64;
        for (i, offset) in offsets.iter().enumerate() {
            let addr = current.checked_add(*offset).ok_or_else(|| {
                TypedFailure::pointer_unreadable(i + 1, current, "offset overflowed")
            })?;
            let last = i + 1 == offsets.len();
            if last {
                final_va = addr;
                steps.push(json!({"step": i + 1, "address": format!("0x{addr:x}"), "offset": format!("0x{offset:x}")}));
            } else {
                let next = read_u64(root.as_ref(), addr).map_err(|e| {
                    TypedFailure::new(
                        "PointerUnreadable",
                        format!(
                            "pointer step {} at 0x{addr:x} could not be read: {}",
                            i + 1,
                            e.message
                        ),
                        "re-check the offsets; a null or stale pointer stops the chain",
                    )
                })?;
                steps.push(json!({"step": i + 1, "address": format!("0x{addr:x}"), "offset": format!("0x{offset:x}"), "pointer": format!("0x{next:x}")}));
                if next == 0 {
                    return Err(TypedFailure::pointer_unreadable(
                        i + 1,
                        addr,
                        "null pointer",
                    ));
                }
                current = next;
            }
        }
        final_va
    };
    let (decoded, _raw, region, module) =
        makingrest_access::read_value_at(root.as_ref(), value_va, ty, args.len)?;
    let session = common::load_session().ok().flatten();
    let binary_id = module
        .as_ref()
        .and_then(|m| common::module_binary_id(&m.path))
        .or_else(|| session.and_then(|s| s.binary.map(|b| b.sha256)));
    let finding = common::record_discovery(
        binary_id.as_deref(),
        "finding",
        &format!(
            "{}+0x{:x}",
            module.as_ref().map(|m| m.name.as_str()).unwrap_or("abs"),
            value_va.saturating_sub(module.as_ref().map(|m| m.base).unwrap_or(0))
        ),
        json!({
            "value": decoded.value,
            "type": ty.to_string(),
            "pointer_path": {"base": base_ref, "offsets": offsets},
        }),
        Some("mem ptr".into()),
    )?;
    common::print_json(&json!({
        "ok": true,
        "base": base_ref,
        "base_address": format!("0x{base_va:x}"),
        "offsets": offsets,
        "steps": steps,
        "address": format!("0x{value_va:x}"),
        "type": ty.to_string(),
        "value": decoded.value,
        "display": decoded.display,
        "region": region,
        "module": module,
        "binary_sha256": binary_id,
        "fact_id": finding,
    }))?;
    Ok(ExitCode::SUCCESS)
}

fn parse_layout(text: &str) -> WbResult<Vec<(String, u64, ValueType)>> {
    let mut out = Vec::new();
    for item in text.split(',') {
        let item = item.trim();
        if item.is_empty() {
            continue;
        }
        let (name, rest) = item.split_once('=').ok_or_else(|| {
            TypedFailure::invalid_argument(
                format!("layout item `{item}` has no ="),
                "use name=offset:type, e.g. health=0x4:u32",
            )
        })?;
        let (offset, ty) = rest.split_once(':').ok_or_else(|| {
            TypedFailure::invalid_argument(
                format!("layout item `{item}` has no :type"),
                "use name=offset:type, e.g. health=0x4:u32",
            )
        })?;
        out.push((name.trim().to_string(), parse_num(offset)?, parse_type(ty)?));
    }
    if out.is_empty() {
        return Err(TypedFailure::invalid_argument(
            "empty struct layout",
            "use name=offset:type,...",
        ));
    }
    Ok(out)
}

/// A field to read from a struct.
struct StructField {
    name: String,
    /// The class that declares it, which can be a base of the one that is read.
    class: String,
    offset: u64,
    ty: ValueType,
    /// How much to read when the type has no size of its own.
    len: usize,
    /// What the dump said about the field.
    about: Value,
    /// What to store once a read confirms the offset. An offset the importer only guessed
    /// has nothing here, since reading some bytes there does not make it right.
    confirms: Option<Value>,
}

/// The instance fields stored for a class and those it derives from, starting with the base,
/// and the names of its static ones, which are not at an offset from any instance.
fn stored_fields(layouts: &Layouts, lineage: &[String]) -> (Vec<StructField>, Vec<String>) {
    let mut fields = Vec::new();
    let mut statics = Vec::new();
    let facts = lineage
        .iter()
        .flat_map(|class| layouts.fields(class).iter().map(move |fact| (class, fact)));
    for (class, fact) in facts {
        let Some((_, name)) = fact.key.rsplit_once("::") else {
            continue;
        };
        let name = name.to_string();
        if fact.value["static"] == true {
            statics.push(name);
            continue;
        }
        let Some(offset) = fact.value["offset"].as_u64() else {
            continue;
        };
        let size = fact.value["size"].as_u64().unwrap_or(0);
        let ty = layouts.value_type(fact.value["ty"].as_str().unwrap_or("u32"), size);
        fields.push(StructField {
            name,
            class: class.clone(),
            offset,
            ty,
            len: match (ty, size) {
                (ValueType::Bytes, 1..=256) => size as usize,
                _ => 256,
            },
            about: fact.value.clone(),
            confirms: (fact.status != makingrest_wbcore::FactStatus::Inferred)
                .then(|| fact.value.clone()),
        });
    }
    (fields, statics)
}

/// What the types of an IL2CPP dump say about a class.
struct StoredClass {
    name: String,
    fields: Vec<StructField>,
    statics: Vec<String>,
    /// How to get to each static field, where the dump says.
    static_paths: Vec<Value>,
    /// Fields that have a place nobody knows.
    unplaced: Vec<String>,
    missing_base: Option<String>,
}

/// Finds a class among the types of an IL2CPP dump, with the fields it inherits and, for
/// `Pool<int>`, those of that instance. None when there is no such dump or class.
fn stored_class(
    db: &makingrest_bindb::BinaryDb,
    binary_id: &str,
    facts: &[makingrest_bindb::FactRecord],
    class: &str,
) -> WbResult<Option<StoredClass>> {
    use makingrest_dump::il2cpp::Types;
    use makingrest_wbcore::FactStatus;
    let classes = db.facts_of_kind(binary_id, "class")?;
    let Some(types) = Types::of_facts(
        classes.iter().map(|fact| (fact.key.as_str(), &fact.value)),
        facts
            .iter()
            .map(|fact| (&fact.value, fact.status == FactStatus::Inferred)),
    ) else {
        return Ok(None);
    };
    let (at, args) = match types.find(class) {
        Ok(found) => found,
        Err(several) if several.is_empty() => return Ok(None),
        Err(several) => {
            return Err(TypedFailure::new(
                "StructAmbiguous",
                format!("several types are named {class}: {}", several.join(", ")),
                "pass --struct with one of these names",
            ));
        }
    };
    let name = types.get(at).name.clone();
    let stored: std::collections::HashMap<&str, &makingrest_bindb::FactRecord> =
        facts.iter().map(|fact| (fact.key.as_str(), fact)).collect();
    let layout = types.layout(at, &args);
    let mut out = StoredClass {
        statics: types.statics(at).map(str::to_string).collect(),
        static_paths: Vec::new(),
        fields: Vec::new(),
        unplaced: Vec::new(),
        missing_base: layout.missing_base,
        name,
    };
    for field in &out.statics {
        let key = format!("{}::{field}", out.name);
        if let Some(fact) = stored.get(key.as_str())
            && let Some(path) = fact.value.get("static_path")
        {
            out.static_paths.push(json!({
                "name": field,
                "type": fact.value["ty"],
                "base": format!("GameAssembly.dll+{}", path["base_rva"].as_str().unwrap_or("0x0")),
                "offsets": path["offsets"],
            }));
        }
    }
    for slot in layout.fields {
        let Some(offset) = slot.offset else {
            out.unplaced.push(slot.name);
            continue;
        };
        let ty = makingrest_dump::value_type(&types.read_as(&slot.ty), slot.size);
        let fact = stored.get(format!("{}::{}", slot.class, slot.name).as_str());
        out.fields.push(StructField {
            offset,
            ty,
            len: match (ty, slot.size) {
                (ValueType::Bytes, 1..=256) => slot.size as usize,
                _ => 256,
            },
            about: Value::Null,
            // What is stored is about the generic class, and not about this instance of it.
            confirms: fact
                .filter(|_| !slot.inferred && !slot.instantiated)
                .map(|fact| fact.value.clone()),
            name: slot.name,
            class: slot.class,
        });
    }
    Ok(Some(out))
}

fn read_struct(args: MemStructArgs) -> Result<ExitCode, TypedFailure> {
    let (_pid, root) = args.target.open()?;
    let base_ref = if let Some(ptr) = &args.ptr {
        AddressRef::parse_loose(ptr, args.module.as_deref()).map_err(|e| {
            TypedFailure::invalid_argument(e, "write the base as module+0xRVA or 0xADDRESS")
        })?
    } else {
        resolve_from_args(
            root.as_ref(),
            args.module.as_deref(),
            args.rva.as_deref(),
            args.addr.as_deref(),
        )?
        .1
    };
    let base_va = makingrest_access::roots::resolve_address(root.as_ref(), &base_ref)?;
    let session = common::load_session().ok().flatten();
    let binary_id = session
        .as_ref()
        .and_then(|s| s.binary.as_ref().map(|b| b.sha256.clone()));

    let mut statics = Vec::new();
    let mut known: Option<StoredClass> = None;
    let mut layouts = None;
    let mut missing = None;
    let fields: Vec<StructField> = if let Some(layout) = &args.layout {
        parse_layout(layout)?
            .into_iter()
            .map(|(name, offset, ty)| StructField {
                name,
                class: args.struct_name.clone().unwrap_or_default(),
                offset,
                ty,
                len: 256,
                about: Value::Null,
                confirms: Some(json!({"offset": offset, "ty": ty.to_string()})),
            })
            .collect()
    } else if let Some(class) = &args.struct_name {
        let id = binary_id.as_deref().ok_or_else(|| {
            TypedFailure::new(
                "SessionMissing",
                "no binary is selected, so a named struct cannot be looked up",
                "run `session init` or pass --layout name=offset:type,...",
            )
        })?;
        let db = common::open_db()?;
        let facts = db.facts_of_kind(id, "field")?;
        known = stored_class(&db, id, &facts, class)?;
        let out;
        (out, statics) = match &mut known {
            Some(known) => (
                std::mem::take(&mut known.fields),
                std::mem::take(&mut known.statics),
            ),
            None => {
                let stored = layouts.insert(Layouts::load(&db, id)?);
                let lineage;
                (lineage, missing) = stored.lineage(class);
                stored_fields(stored, &lineage)
            }
        };
        if out.is_empty() {
            return Err(TypedFailure::new(
                "StructNotFound",
                if statics.is_empty() {
                    format!("no fields are stored for struct {class}")
                } else {
                    format!("struct {class} has only static fields, which no instance holds")
                },
                "import an engine dump (`makingrest-wb dump import`) or pass --layout",
            ));
        }
        out
    } else {
        return Err(TypedFailure::invalid_argument(
            "no struct layout was given",
            "pass --layout name=offset:type,... or --struct <Class>",
        ));
    };

    let mut results = Vec::new();
    let mut confirmed = 0usize;
    let mut db = if args.struct_name.is_some() {
        Some(common::open_db()?)
    } else {
        None
    };
    let read = |address: u64, len: usize| root.read(address, len).ok();
    for field in &fields {
        let StructField {
            name, offset, ty, ..
        } = field;
        let va = base_va.checked_add(*offset).ok_or_else(|| {
            TypedFailure::invalid_argument(
                format!("field `{name}` offset 0x{offset:x} overflows base 0x{base_va:x}"),
                "check the struct base and field offsets",
            )
        })?;
        let entry = match makingrest_access::read_value_at(root.as_ref(), va, *ty, field.len) {
            Ok((decoded, raw, _region, _module)) => {
                if let (Some(db), Some(id), Some(value)) =
                    (db.as_mut(), binary_id.as_deref(), &field.confirms)
                {
                    let mut value = value.clone();
                    if ty.fixed_size().is_some() || value.get("size").is_none() {
                        value["size"] = raw.len().into();
                    }
                    let _ = common::record_fact(
                        db,
                        id,
                        "field",
                        &format!("{}::{name}", field.class),
                        value,
                        makingrest_wbcore::FactStatus::Confirmed,
                        makingrest_wbcore::Confidence::High,
                        Some(format!("mem struct read at 0x{va:x}")),
                    );
                    confirmed += 1;
                }
                let mut entry = json!({
                    "name": name,
                    "offset": format!("0x{offset:x}"),
                    "type": ty.to_string(),
                    "address": format!("0x{va:x}"),
                    "ok": true,
                    "value": decoded.value,
                    "display": decoded.display,
                    "raw_hex": makingrest_wbcore::ids::hex(&raw),
                });
                if let Some(layouts) = &layouts {
                    for (key, value) in layouts.explain(&field.about, &raw, &read) {
                        entry[key] = value;
                    }
                }
                if field.about["bit"].is_u64() {
                    entry["bit"] = field.about["bit"].clone();
                }
                if layouts.is_some() && args.struct_name.as_ref() != Some(&field.class) {
                    entry["declared_by"] = field.class.clone().into();
                }
                if field.confirms.is_none() {
                    entry["inferred"] = true.into();
                }
                if known
                    .as_ref()
                    .is_some_and(|known| known.name != field.class)
                {
                    entry["declared_by"] = field.class.clone().into();
                }
                entry
            }
            Err(e) => ErrorEnvelope::from(e).with_result(json!({
                "name": name,
                "offset": format!("0x{offset:x}"),
                "type": ty.to_string(),
                "address": format!("0x{va:x}"),
            })),
        };
        results.push(entry);
    }
    let mut out = json!({
        "ok": true,
        "base": base_ref,
        "base_address": format!("0x{base_va:x}"),
        "struct": args.struct_name,
        "confirmed": confirmed,
        "fields": results,
        "skipped_static": statics,
    });
    if let Some(known) = known {
        // Each of these can be read with `mem ptr`.
        if !known.static_paths.is_empty() {
            out["static_paths"] = known.static_paths.into();
        }
        if !known.unplaced.is_empty() {
            out["unknown_offsets"] = known.unplaced.into();
        }
        if let Some(base) = known.missing_base {
            out["missing_base"] = base.into();
        }
    }
    if let Some(base) = missing {
        // Its fields are left out, as no dump that has it was imported.
        out["missing_base"] = base.into();
    }
    common::print_json(&out)?;
    Ok(ExitCode::SUCCESS)
}

fn scan(args: MemScanArgs) -> Result<ExitCode, TypedFailure> {
    let (_pid, root) = args.target.open()?;
    let ty = parse_type(&args.ty)?;
    let needle = makingrest_access::encode(ty, &args.value)?;
    let sig = makingrest_static::Signature {
        bytes: needle.clone(),
        mask: vec![0xFF; needle.len()],
    };
    let modules = root.modules().unwrap_or_default();
    let ranges: Vec<(u64, u64)> = if let Some(name) = &args.module {
        let m = makingrest_access::find_module(&modules, name)?;
        vec![(m.base, m.size)]
    } else {
        root.regions()?
            .into_iter()
            .filter(|r| r.readable())
            .map(|r| (r.base, r.size))
            .collect()
    };
    let overlap = needle.len().saturating_sub(1);
    let chunk = 1024 * 1024usize;
    let mut scanned = 0u64;
    let mut matches = Vec::new();
    let mut truncated = false;
    'outer: for (base, size) in ranges {
        let mut offset = 0u64;
        while offset < size {
            if scanned >= args.max_bytes {
                truncated = true;
                break 'outer;
            }
            let want = ((size - offset) as usize).min(chunk + overlap);
            let want = want.min((args.max_bytes - scanned) as usize + overlap);
            let Ok(bytes) = root.read(base + offset, want) else {
                offset += chunk as u64;
                continue;
            };
            if bytes.is_empty() {
                offset += chunk as u64;
                continue;
            }
            for pos in find_all(&bytes, &sig) {
                let addr = base + offset + pos as u64;
                if let Some(align) = args.alignment
                    && align > 0
                    && !addr.is_multiple_of(align)
                {
                    continue;
                }
                if matches
                    .iter()
                    .any(|m: &Value| m["address"] == format!("0x{addr:x}"))
                {
                    continue;
                }
                let module = module_at(&modules, addr);
                matches.push(json!({
                    "address": format!("0x{addr:x}"),
                    "module": module.as_ref().map(|m| m.name.clone()),
                    "rva": module.as_ref().map(|m| format!("0x{:x}", addr - m.base)),
                }));
                if matches.len() >= args.max {
                    truncated = true;
                    break 'outer;
                }
            }
            scanned += bytes.len() as u64;
            if want < chunk {
                break;
            }
            offset += chunk as u64;
        }
    }
    common::print_json(&json!({
        "ok": !matches.is_empty(),
        "empty": matches.is_empty(),
        "type": ty.to_string(),
        "encoded_hex": makingrest_wbcore::ids::hex(&needle),
        "scanned_bytes": scanned,
        "truncated": truncated,
        "count": matches.len(),
        "matches": matches,
    }))?;
    Ok(ExitCode::SUCCESS)
}

fn snap(args: MemSnapArgs) -> Result<ExitCode, TypedFailure> {
    let path = common::snapshot_path(&args.tag)?;
    let pid = common::resolve_pid(args.target.pid, args.target.session)?;
    // Held from before the root opens until the capture ends, so the start time is that
    // of the process being read. A DMA pid is on the other machine, where this one cannot
    // look it up.
    let process = (common::root_kind(&args.target.root)? != "dma")
        .then(|| PinnedProcess::open(pid).ok())
        .flatten();
    let root = common::open_root(&args.target.root, pid, args.target.dma_root.as_deref())?;
    let session = common::load_session().ok().flatten();
    let binary_id = session.and_then(|s| s.binary.map(|b| b.sha256));
    let mut snapshot = makingrest_access::snapshot(
        root.as_ref(),
        &args.tag,
        binary_id,
        args.module.as_deref(),
        args.max_region_bytes,
        args.max_total_bytes,
    )?;
    snapshot.process_start_time = process.as_ref().and_then(PinnedProcess::start_time);
    snapshot.save(&path)?;
    common::print_json(&json!({
        "ok": true,
        "tag": args.tag,
        "pid": pid,
        "process_start_time": snapshot.process_start_time,
        "path": path,
        "regions": snapshot.regions.len(),
        "bytes": snapshot.bytes,
        "truncated": snapshot.truncated,
    }))?;
    Ok(ExitCode::SUCCESS)
}

fn diff(args: MemDiffArgs) -> Result<ExitCode, TypedFailure> {
    let before = Snapshot::load(&common::snapshot_path(&args.before)?)?;
    let after = Snapshot::load(&common::snapshot_path(&args.after)?)?;
    let filter = DiffFilter {
        int_delta_min: args.int_delta_min,
        float_eps: args.float_eps,
        pointers: !args.no_pointers,
        max_results: args.max,
        module: args.module,
    };
    let result = makingrest_access::diff(&before, &after, &filter)?;
    common::print_json(&json!({
        "ok": !result.changes.is_empty(),
        "empty": result.changes.is_empty(),
        "before": args.before,
        "after": args.after,
        "warning": result.launch.warning(),
        "result": result,
    }))?;
    Ok(ExitCode::SUCCESS)
}

fn trace_writer(args: MemTraceArgs) -> Result<ExitCode, TypedFailure> {
    let (_pid, root) = args.target.open()?;
    let (va, reference) = resolve_from_args(
        root.as_ref(),
        args.module.as_deref(),
        args.rva.as_deref(),
        args.addr.as_deref(),
    )?;
    let client = makingrest_access::CeClient::from_env();
    let mut outcome = makingrest_access::trace_writer_with_ce(
        &client,
        root.info().pid.unwrap_or(0),
        va,
        args.size,
    )?;
    if let makingrest_access::TraceOutcome::Degraded(deg) = &mut outcome {
        // Static fallback: direct call and RIP-relative references in the module file.
        let session = common::load_session().ok().flatten();
        let module_info = root
            .modules()
            .ok()
            .and_then(|ms| module_at(&ms, va).cloned());
        let binary_path = module_info
            .as_ref()
            .map(|m| PathBuf::from(&m.path))
            .filter(|p| p.is_file())
            .or_else(|| {
                session
                    .and_then(|s| s.binary.map(|b| PathBuf::from(b.path)))
                    .filter(|p| p.is_file())
            });
        let target_rva = match (&module_info, reference.rva()) {
            (Some(m), _) => va.saturating_sub(m.base),
            (None, Some(rva)) => rva,
            (None, None) => va,
        };
        if let Some(path) = binary_path
            && let Ok(pe) =
                makingrest_static::PeFile::parse(std::fs::read(&path).unwrap_or_default())
        {
            let hint = makingrest_static::trace::xref_hint(&pe, target_rva);
            deg.xrefs = hint
                .xrefs
                .into_iter()
                .map(|x| {
                    if let Some(m) = &module_info {
                        AddressRef::module_rva(m.name.clone(), x.from_rva)
                    } else {
                        AddressRef::absolute(pe.image_base + x.from_rva)
                    }
                })
                .collect();
        }
    }
    common::print_json(&json!({
        "ok": true,
        "pid": root.info().pid,
        "address": format!("0x{va:x}"),
        "address_ref": reference,
        "outcome": outcome,
        "traced_at": now_ms(),
    }))?;
    Ok(ExitCode::SUCCESS)
}
