//! Managed types, members, and references read from an assembly's own metadata. Names are
//! the ones the source had, and offsets are the ones Unity's Mono gives each field.

use makingrest_static::clr::{
    ClrAssembly, ClrField, ClrMethod, ClrType, MemberUse, TypeKind, TypeName, UseKind,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};

/// Most calls and fields listed with a decompiled method.
const LIST_CAP: usize = 80;
/// How many compiler-made methods are read as part of the one they came from.
const BODY_CAP: usize = 64;

/// What a name given to a tool stands for.
pub enum Target<'a> {
    /// One method, or every overload of it.
    Methods(&'a ClrType, Vec<&'a ClrMethod>),
    Field(&'a ClrType, &'a ClrField),
    Type(&'a ClrType),
}

fn hex(value: u32) -> String {
    format!("{value:#x}")
}

/// A name without type arguments or arity, so ``Pool`1+Entry``, `Pool<T>/Entry`, and
/// `Pool.Entry` are the same. The `<Respawn>` of a compiler-made name stays.
pub fn plain(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut depth = 0i32;
    let mut chars = name.trim().chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '<' if depth > 0 || out.ends_with(|c: char| c.is_alphanumeric() || c == '_') => {
                depth += 1;
            }
            '>' if depth > 0 => depth -= 1,
            _ if depth > 0 => {}
            '`' => while chars.next_if(char::is_ascii_digit).is_some() {},
            '+' | '/' => out.push('.'),
            _ => out.push(c.to_ascii_lowercase()),
        }
    }
    out
}

/// Whether `asked` is the name of a type, or the end of its full name.
pub fn same_type(full: &str, asked: &str) -> bool {
    let (full, asked) = (plain(full), plain(asked));
    full == asked || full.ends_with(&format!(".{asked}"))
}

/// Splits `Type.Method` or `Type::Method`.
pub fn split_member(name: &str) -> (Option<&str>, &str) {
    let name = name.trim();
    if let Some((ty, member)) = name.rsplit_once("::") {
        return (Some(ty.trim()), member.trim());
    }
    for constructor in [".ctor", ".cctor"] {
        if let Some(ty) = name.strip_suffix(constructor) {
            let ty = ty.trim_end_matches('.');
            return (Some(ty).filter(|ty| !ty.is_empty()), constructor);
        }
    }
    let mut depth = 0i32;
    let dot = name.char_indices().rev().find(|(_, c)| {
        match c {
            '>' => depth += 1,
            '<' => depth -= 1,
            _ => {}
        }
        depth == 0 && *c == '.'
    });
    match dot {
        Some((at, _)) => (Some(&name[..at]), &name[at + 1..]),
        None => (None, name),
    }
}

/// The types a name stands for. A full name wins over the end of a longer one.
fn types_named<'a>(assembly: &'a ClrAssembly, name: &str) -> Vec<&'a ClrType> {
    let name = plain(name);
    let ending = format!(".{name}");
    let mut exact = Vec::new();
    let mut partial = Vec::new();
    for ty in assembly.types() {
        let full = plain(&ty.name.full());
        if full == name {
            exact.push(ty);
        } else if full.ends_with(&ending) {
            partial.push(ty);
        }
    }
    if exact.is_empty() { partial } else { exact }
}

/// The methods of one type that a name stands for. A property stands for its accessors.
fn methods_named<'a>(ty: &'a ClrType, name: &str) -> Vec<&'a ClrMethod> {
    let wanted = plain(name);
    let pick = |test: &dyn Fn(&str) -> bool| -> Vec<&'a ClrMethod> {
        ty.methods
            .iter()
            .filter(|m| test(&m.name.to_ascii_lowercase()))
            .collect()
    };
    let exact: Vec<&ClrMethod> = ty.methods.iter().filter(|m| m.name == name).collect();
    if !exact.is_empty() {
        return exact;
    }
    let found = pick(&|m| m == wanted);
    if !found.is_empty() {
        return found;
    }
    let simple = plain(&ty.name.name);
    if simple.rsplit('.').next() == Some(wanted.as_str()) {
        return pick(&|m| m == ".ctor");
    }
    let accessors = ["get_", "set_"].map(|role| format!("{role}{wanted}"));
    let found = pick(&|m| accessors.iter().any(|a| a == m));
    if !found.is_empty() {
        return found;
    }
    // An explicit implementation: `System.IDisposable.Dispose`.
    let ending = format!(".{wanted}");
    pick(&|m| m.ends_with(&ending))
}

/// Finds what `Type.Method`, `Namespace.Type::Method`, a bare method name, a field, or a
/// type name stands for. A member of a base class can be named through a derived one.
pub fn find<'a>(assembly: &'a ClrAssembly, name: &str) -> Result<Target<'a>, String> {
    let (type_name, member) = split_member(name);
    let types: Vec<&ClrType> = match type_name {
        Some(type_name) => types_named(assembly, type_name),
        None => assembly.types().iter().collect(),
    };
    let mut methods: Vec<(&ClrType, Vec<&ClrMethod>)> = Vec::new();
    let mut fields: Vec<(&ClrType, &ClrField)> = Vec::new();
    for ty in types {
        let mut owners = vec![ty];
        if type_name.is_some() {
            owners.extend(assembly.bases(ty));
        }
        for owner in owners {
            // A field `health` often has a property `Health` around it.
            let exact = owner.fields.iter().find(|f| f.name == member);
            if exact.is_none() || owner.methods.iter().any(|m| m.name == member) {
                let found = methods_named(owner, member);
                if !found.is_empty() {
                    methods.push((owner, found));
                    break;
                }
            }
            let mut own = owner.fields.iter();
            if let Some(field) = exact.or_else(|| own.find(|f| f.name.eq_ignore_ascii_case(member)))
            {
                fields.push((owner, field));
                break;
            }
        }
    }
    // A bare name is more likely one from the source than one the compiler made.
    if methods.iter().any(|(ty, _)| !ty.is_generated()) {
        methods.retain(|(ty, _)| !ty.is_generated());
    }
    let mut seen = HashSet::new();
    methods.retain(|(ty, _)| seen.insert(ty.token));
    let ambiguous = |kind: &str, names: Vec<String>| {
        let shown = names.iter().take(6).cloned().collect::<Vec<_>>().join(", ");
        format!("`{name}` matches more than one .NET {kind} ({shown}); give Type.Method")
    };
    match methods.len() {
        0 => {}
        1 => {
            let (ty, found) = methods.remove(0);
            return Ok(Target::Methods(ty, found));
        }
        _ => {
            let names = methods
                .iter()
                .map(|(ty, found)| format!("{}.{}", ty.name.full(), found[0].name));
            return Err(ambiguous("method", names.collect()));
        }
    }
    let types = types_named(assembly, name);
    match types[..] {
        [] => {}
        [ty] => return Ok(Target::Type(ty)),
        _ => {
            let names = types.iter().map(|ty| ty.name.full()).collect();
            return Err(ambiguous("type", names));
        }
    }
    match fields[..] {
        [] => Err(format!(
            "no .NET method, field, or type `{name}` in the assembly; use re_search kind=symbols or re_inspect view=types"
        )),
        [(ty, field)] => Ok(Target::Field(ty, field)),
        _ => {
            let names = fields
                .iter()
                .map(|(ty, field)| format!("{}.{}", ty.name.full(), field.name));
            Err(ambiguous("field", names.collect()))
        }
    }
}

/// How the offsets in a result are to be read.
fn offset_note(assembly: &ClrAssembly) -> String {
    if !assembly.is_unity_mono() {
        return "no offsets: UnityEngine.dll is not beside this assembly, and only Unity Mono's field layout is known".into();
    }
    format!(
        "offset is from the start of the object, with its {:#x}-byte header, or from the start of a struct. static_offset is into the class's static storage and never applies to an instance. A field without one follows a field whose size depends on a type argument or a missing assembly",
        assembly.header_size()
    )
}

fn field_row(field: &ClrField) -> Value {
    let mut row = json!({
        "kind": if field.is_const() { "const" } else { "field" },
        "name": field.name,
        "signature": field.signature(),
    });
    if let Some(value) = &field.constant {
        row["value"] = json!(value);
        return row;
    }
    if field.is_static {
        row["static"] = json!(true);
    }
    if let Some(offset) = field.offset {
        let key = if field.is_static {
            "static_offset"
        } else {
            "offset"
        };
        row[key] = json!(hex(offset));
    }
    if let Some(size) = field.size {
        row["size"] = json!(size);
    }
    row
}

fn member_rows(ty: &ClrType) -> Vec<(&str, String, Value)> {
    let mut rows = Vec::new();
    for field in &ty.fields {
        if ty.kind == TypeKind::Enum {
            // The other field is where an instance keeps its value.
            if let Some(value) = &field.constant {
                let signature = format!("{} = {value}", field.name);
                rows.push((
                    field.name.as_str(),
                    signature.clone(),
                    json!({"kind": "enum_value", "name": field.name, "signature": signature, "value": value}),
                ));
            }
            continue;
        }
        rows.push((field.name.as_str(), field.signature(), field_row(field)));
    }
    for property in &ty.properties {
        rows.push((
            &property.name,
            property.signature.clone(),
            json!({"kind": "property", "name": property.name, "signature": property.signature}),
        ));
    }
    // A property already shows its accessors.
    let accessors: HashSet<String> = ty
        .properties
        .iter()
        .flat_map(|p| ["get_", "set_"].map(|role| format!("{role}{}", p.name)))
        .collect();
    for method in &ty.methods {
        if accessors.contains(&method.name) {
            continue;
        }
        let mut row = json!({
            "kind": "method",
            "name": method.name,
            "signature": method.signature,
        });
        if let Some((dll, entry)) = &method.import {
            row["dll"] = json!(dll);
            row["entry_point"] = json!(entry);
        }
        rows.push((&method.name, method.signature.clone(), row));
    }
    rows
}

/// Whether a base type says nothing its derived type's kind does not.
fn is_implied(base: &TypeName) -> bool {
    base.namespace == "System"
        && ["Object", "ValueType", "Enum", "MulticastDelegate"].contains(&base.name.as_str())
}

pub fn types_json(assembly: &ClrAssembly, filter: Option<&str>, limit: usize) -> Value {
    let needle = filter.map(str::to_ascii_lowercase);
    let wanted = filter.map(plain);
    // The type that was asked for, then those that mention it, then compiler-made ones.
    let mut found: Vec<(u8, bool, &ClrType)> = Vec::new();
    for ty in assembly.types() {
        let full = ty.name.full();
        let name = plain(&full);
        let exact = wanted
            .as_ref()
            .is_some_and(|w| name == *w || name.ends_with(&format!(".{w}")));
        let by_name = exact
            || needle.as_ref().is_none_or(|n| {
                full.to_ascii_lowercase().contains(n)
                    || wanted.as_ref().is_some_and(|w| name.contains(w))
            });
        let by_member = || {
            let needle = needle.as_deref().unwrap_or_default();
            member_rows(ty).iter().any(|(name, signature, _)| {
                name.to_ascii_lowercase().contains(needle)
                    || signature.to_ascii_lowercase().contains(needle)
            })
        };
        if by_name || by_member() {
            let rank = match (exact, ty.is_generated()) {
                (true, _) => 0,
                (_, false) => 1,
                _ => 2,
            };
            found.push((rank, by_name, ty));
        }
    }
    found.sort_by_key(|(rank, by_name, _)| (*rank, !by_name));
    let rows: Vec<Value> = found
        .iter()
        .take(limit)
        .map(|(_, by_name, ty)| {
            let mut row = json!({"name": ty.name.full(), "kind": ty.kind.as_str()});
            if let Some(base) = ty.base.as_ref().filter(|base| !is_implied(base)) {
                row["base"] = json!(base.full());
            }
            if !ty.interfaces.is_empty() {
                let names: Vec<String> = ty.interfaces.iter().map(TypeName::full).collect();
                row["interfaces"] = json!(names);
            }
            if let Some(size) = ty.size {
                row["size"] = json!(hex(size));
            }
            let needle = needle.as_deref().filter(|_| !by_name);
            let members: Vec<Value> = member_rows(ty)
                .into_iter()
                .filter(|(name, signature, _)| {
                    needle.is_none_or(|n| {
                        name.to_ascii_lowercase().contains(n)
                            || signature.to_ascii_lowercase().contains(n)
                    })
                })
                .map(|(_, _, row)| row)
                .collect();
            row["members"] = json!(members);
            // An instance also holds these. Listing every type would repeat them too often.
            if filter.is_some() && *by_name {
                let inherited: Vec<Value> = assembly
                    .inherited_fields(ty)
                    .into_iter()
                    .map(|(owner, field)| {
                        let mut row = field_row(&field);
                        row["from"] = json!(owner.full());
                        row
                    })
                    .collect();
                if !inherited.is_empty() {
                    row["inherited"] = json!(inherited);
                }
            }
            row
        })
        .collect();
    json!({
        "types": rows,
        "matched": found.len(),
        "offsets": offset_note(assembly),
        "source": "metadata",
    })
}

pub fn native_json(assembly: &ClrAssembly, filter: Option<&str>, limit: usize) -> Value {
    let needle = filter.map(str::to_ascii_lowercase);
    let matches = |texts: &[&str]| {
        needle
            .as_deref()
            .is_none_or(|n| texts.iter().any(|t| t.to_ascii_lowercase().contains(n)))
    };
    let mut native = Vec::new();
    let mut structs = Vec::new();
    for ty in assembly.types() {
        let name = ty.name.full();
        if let Some(layout) = &ty.layout
            && matches(&[&name])
        {
            let fields: Vec<Value> = ty
                .fields
                .iter()
                .filter(|f| !f.is_static)
                .map(field_row)
                .collect();
            structs.push(json!({
                "type": name,
                "kind": ty.kind.as_str(),
                "layout": layout,
                "size": ty.size.map(hex),
                "fields": fields,
            }));
        }
        for method in &ty.methods {
            if let Some((dll, entry)) = &method.import
                && matches(&[&method.name, &name, dll, entry])
            {
                native.push(json!({
                    "type": name,
                    "method": method.name,
                    "dll": dll,
                    "entry_point": entry,
                    "signature": method.signature,
                }));
            }
        }
    }
    native.truncate(limit);
    structs.truncate(limit);
    json!({"native": native, "structs": structs, "source": "metadata"})
}

pub fn symbols(assembly: &ClrAssembly, query: &str, limit: usize) -> Vec<String> {
    let query = query.to_ascii_lowercase();
    let mut out = Vec::new();
    for ty in assembly.types() {
        let name = ty.name.full();
        let by_name = name.to_ascii_lowercase().contains(&query);
        if by_name {
            out.push(format!("{} {name}", ty.kind.as_str()));
        }
        for (member, signature, row) in member_rows(ty) {
            if by_name || member.to_ascii_lowercase().contains(&query) {
                let offset = row["offset"].as_str();
                let offset = offset.map_or(String::new(), |at| format!(" (offset {at})"));
                out.push(format!("{name}.{member}: {signature}{offset}"));
            }
        }
        if out.len() >= limit {
            break;
        }
    }
    out.truncate(limit);
    out
}

pub fn procedures(assembly: &ClrAssembly, query: &str, limit: usize) -> Vec<Value> {
    let query = query.to_ascii_lowercase();
    let mut out = Vec::new();
    for ty in assembly.types() {
        let name = ty.name.full();
        let by_name = name.to_ascii_lowercase().contains(&query);
        for method in &ty.methods {
            if by_name || method.name.to_ascii_lowercase().contains(&query) {
                out.push(json!({
                    "name": format!("{name}.{}", method.name),
                    "type": name,
                    "signature": method.signature,
                    // Mono compiles a method when it first runs, so it has no fixed RVA.
                    "rva": Value::Null,
                    "source": "dotnet",
                }));
                if out.len() >= limit {
                    return out;
                }
            }
        }
    }
    out
}

/// What a method does, with the lambdas, coroutine steps, and async steps that the compiler
/// moved out of it.
fn whole_uses(assembly: &ClrAssembly, methods: &[&ClrMethod]) -> Vec<MemberUse> {
    let mut queue: Vec<u32> = methods.iter().map(|m| m.token).collect();
    let mut seen: HashSet<u32> = queue.iter().copied().collect();
    let mut out = Vec::new();
    let mut at = 0;
    while at < queue.len() && at < BODY_CAP {
        for used in assembly.uses(queue[at]) {
            let owner = used
                .definition
                .and_then(|definition| owner_of(assembly, definition));
            let Some(owner) = owner.filter(|ty| ty.is_generated() || used.name.starts_with('<'))
            else {
                out.push(used);
                continue;
            };
            let step = owner.methods.iter().find(|m| m.name == "MoveNext");
            // Its constructor only stores what the method hands it.
            let runs = matches!(used.kind, UseKind::Call | UseKind::Delegate);
            let direct = used.definition.filter(|_| runs);
            for next in step.map(|m| m.token).into_iter().chain(direct) {
                if seen.insert(next) {
                    queue.push(next);
                }
            }
            // An auto-property's field is compiler-made too, but it holds the game's data.
            if !owner.is_generated() && used.kind.is_field() {
                out.push(used);
            }
        }
        at += 1;
    }
    out
}

fn owner_of(assembly: &ClrAssembly, definition: u32) -> Option<&ClrType> {
    if let Some((ty, _)) = assembly.method(definition) {
        return Some(ty);
    }
    let mut types = assembly.types().iter();
    types.find(|ty| ty.fields.iter().any(|field| field.token == definition))
}

/// The calls and field accesses of a method, for a result that shows its code.
pub fn references(assembly: &ClrAssembly, methods: &[&ClrMethod]) -> (Vec<Value>, Vec<Value>) {
    let mut calls: Vec<String> = Vec::new();
    let mut seen = HashSet::new();
    // By name, so a field that is read and written has one row.
    let mut fields: BTreeMap<String, (MemberUse, Vec<&'static str>)> = BTreeMap::new();
    for used in whole_uses(assembly, methods) {
        let name = used.full_name();
        if used.kind.is_field() {
            let access = used.kind.as_str();
            let (_, how) = fields.entry(name).or_insert((used, Vec::new()));
            if !how.contains(&access) {
                how.push(access);
            }
            continue;
        }
        let call = match used.kind {
            UseKind::New => format!("new {}({})", used.owner.full(), used.ty),
            UseKind::Delegate => format!("delegate {name}{}({})", used.type_args, used.ty),
            _ => format!("{name}{}({})", used.type_args, used.ty),
        };
        if seen.insert(call.clone()) {
            calls.push(call);
        }
    }
    let calls = calls.into_iter().take(LIST_CAP).map(Value::from).collect();
    let fields = fields
        .into_iter()
        .take(LIST_CAP)
        .map(|(name, (used, how))| {
            let mut row = json!({"name": name, "type": used.ty, "access": how.join(", ")});
            place(&mut row, used.is_static, used.offset);
            row
        })
        .collect();
    (calls, fields)
}

/// Says where a field is without letting a static pass for an instance field.
fn place(row: &mut Value, is_static: bool, offset: Option<u32>) {
    if is_static {
        row["static"] = json!(true);
    } else if let Some(offset) = offset {
        row["offset"] = json!(hex(offset));
    }
}

pub fn callees(assembly: &ClrAssembly, methods: &[&ClrMethod]) -> Vec<Value> {
    let mut seen = HashSet::new();
    whole_uses(assembly, methods)
        .into_iter()
        .filter(|used| !used.kind.is_field())
        .filter(|used| {
            let types = (used.type_args.clone(), used.ty.clone());
            seen.insert((used.full_name(), types, used.kind))
        })
        .map(|used| {
            let mut row = json!({
                "name": used.full_name(),
                "parameters": used.ty,
                "kind": used.kind.as_str(),
            });
            if !used.type_args.is_empty() {
                row["type_args"] = json!(used.type_args);
            }
            row
        })
        .collect()
}

/// The method in the source that a compiler-made one came from: `Player.Respawn` for
/// `Player.<Respawn>d__15.MoveNext`.
fn source_method(ty: &ClrType, method: &ClrMethod) -> Option<String> {
    let full = ty.name.full();
    let start = if full.starts_with('<') {
        Some(0)
    } else {
        full.find(".<").map(|at| at + 1)
    };
    let (outer, class) = match start {
        Some(at) => (full[..at].trim_end_matches('.'), &full[at..]),
        None => (full.as_str(), ""),
    };
    let inside = |name: &str| {
        let name = name.strip_prefix('<')?.split_once('>')?.0;
        (!name.is_empty()).then(|| name.to_string())
    };
    // A closure class is named after nothing, but its methods are.
    let name = inside(class).or_else(|| inside(&method.name))?;
    Some(if outer.is_empty() {
        name
    } else {
        format!("{outer}.{name}")
    })
}

fn user_row(assembly: &ClrAssembly, user: u32) -> Option<Value> {
    let (ty, method) = assembly.method(user)?;
    let compiled = format!("{}.{}", ty.name.full(), method.name);
    Some(match source_method(ty, method) {
        Some(name) => json!({"name": name, "compiled_as": compiled}),
        None => json!({"name": compiled}),
    })
}

/// The methods that call one, also through a base class or interface it implements.
pub fn callers(assembly: &ClrAssembly, methods: &[&ClrMethod]) -> Vec<Value> {
    let own: Vec<u32> = methods.iter().map(|m| m.token).collect();
    let declared: Vec<u32> = own
        .iter()
        .flat_map(|method| assembly.declarations(*method))
        .filter(|method| !own.contains(method))
        .collect();
    let all: Vec<u32> = own.iter().chain(&declared).copied().collect();
    let mut rows = Vec::new();
    for (user, target, kind) in assembly.users(&all) {
        let Some(mut row) = user_row(assembly, user) else {
            continue;
        };
        row["kind"] = json!(kind.as_str());
        if declared.contains(&target)
            && let Some((ty, method)) = assembly.method(target)
        {
            // The object may be of this type or of any other that implements it.
            row["through"] = json!(format!("{}.{}", ty.name.full(), method.name));
        }
        if !rows.contains(&row) {
            rows.push(row);
        }
    }
    rows
}

/// The methods that read or write a field.
pub fn field_users(assembly: &ClrAssembly, ty: &ClrType, field: &ClrField) -> Value {
    let mut users: Vec<Value> = Vec::new();
    for (user, _, kind) in assembly.users(&[field.token]) {
        let Some(mut row) = user_row(assembly, user) else {
            continue;
        };
        row["access"] = json!(kind.as_str());
        if !users.contains(&row) {
            users.push(row);
        }
    }
    let mut out = json!({
        "field": format!("{}.{}", ty.name.full(), field.name),
        "type": ty.name.full(),
        "signature": field.signature(),
        "count": users.len(),
        "callers": users,
        "source": "metadata",
    });
    place(&mut out, field.is_static, field.offset);
    if let Some(value) = &field.constant {
        out["value"] = json!(value);
        out["note"] =
            json!("a constant is compiled into the code that uses it, so nothing reads it");
    }
    out
}
