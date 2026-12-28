//! Which fields lead to a type: those that hold it, the collections of it, and the way to it
//! from a static field. The names of an obfuscated game say nothing, but its types still do.

use super::{Found, Kind, TypeDef, TypeName, Types, kind_text};
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};

/// The name for types outside any namespace, in filters and counts.
pub const GLOBAL: &str = "global";
/// Longer type names are cut.
const MAX_TYPE_CHARS: usize = 160;
/// Namespaces counted by name.
const MAX_NAMESPACES: usize = 10;

#[derive(Debug, Clone)]
pub struct RefQuery {
    /// Also what leads to the subclasses of the type.
    pub derived: bool,
    /// Only holders in these namespaces or inside them, when there are any.
    pub namespaces: Vec<String>,
    /// No holders in these, such as those of plugins.
    pub excluded: Vec<String>,
    /// Most fields on the way from an owner.
    pub depth: usize,
    /// Most entries of each list.
    pub limit: usize,
}

/// How a field has the type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum How {
    Field,
    Array,
    /// Of a list, set, queue, or the like.
    Element,
    DictionaryKey,
    DictionaryValue,
    /// Of another generic type, such as a delegate, which may not hold one at all.
    Argument,
}

impl How {
    fn is_collection(self) -> bool {
        !matches!(self, Self::Field | Self::Argument)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Reference {
    /// The class that declares the field.
    pub class: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    /// None when the class derives from a collection of the type.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
    /// None when the dump leaves it open.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub offset: Option<String>,
    pub ty: String,
    pub how: How,
    /// The key type of a dictionary with the type as its value.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(rename = "static", skip_serializing_if = "is_false")]
    pub is_static: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub static_path: Option<Value>,
    /// The field is the value itself, with no pointer to follow.
    #[serde(skip_serializing_if = "is_false")]
    pub inline: bool,
    /// Several types have the name the dump writes, and this is one of them.
    #[serde(skip_serializing_if = "is_false")]
    pub ambiguous: bool,
}

/// Where the way to a type starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Start {
    /// A static field.
    Static,
    /// No field is declared with the first class or a subclass of it. One declared with a
    /// base or an interface may still hold it.
    Unreferenced,
    /// Only classes further along the way refer to the first class.
    Cycle,
    /// The way goes on beyond the depth asked for.
    Depth,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Chain {
    pub start: Start,
    /// The field of the owner first, and the one that has the type last.
    pub path: Vec<Reference>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Target {
    pub name: String,
    pub kind: &'static str,
    /// Empty for the global namespace.
    pub namespace: Option<String>,
    pub assembly: Option<String>,
    pub parent: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RefReport {
    pub class: Target,
    /// Subclasses that were looked for too.
    pub subclasses: usize,
    pub references: Vec<Reference>,
    pub reference_count: usize,
    pub collections: Vec<Reference>,
    pub collection_count: usize,
    /// The shortest way from each owner, those from static fields first.
    pub owners: Vec<Chain>,
    pub owner_count: usize,
    /// Where the holders are, before any filter, for the namespaces with the most.
    pub by_namespace: BTreeMap<String, usize>,
    /// References and collections the namespace filters left out.
    pub filtered: usize,
    /// A list has fewer entries than its count.
    pub truncated: bool,
}

fn is_false(value: &bool) -> bool {
    !value
}

#[derive(Debug, Clone)]
struct Edge {
    owner: usize,
    /// None for the base of the owner.
    field: Option<usize>,
    how: How,
    key: Option<String>,
    ambiguous: bool,
}

/// A class on the way to the type, and how it leads there.
struct Node<'a> {
    at: usize,
    via: Option<(&'a Edge, usize)>,
    depth: usize,
}

/// A way to the type: how it starts, the static field it starts with, and the node it goes on
/// from.
type Way<'a> = (Start, Option<&'a Edge>, usize);

/// What the type arguments of a generic type are to it.
enum Generic {
    Dictionary,
    List,
    /// It has its arguments as its own fields.
    Tuple,
    Other,
}

fn generic(name: &TypeName) -> Generic {
    let last = name.path.rsplit('.').next().unwrap_or("");
    let ends = |words: &[&str]| words.iter().any(|word| last.ends_with(word));
    if matches!(
        last,
        "KeyValuePair" | "ValueTuple" | "Tuple" | "Nullable" | "Lazy"
    ) {
        return Generic::Tuple;
    }
    match name.args.len() {
        2 if ends(&["Dictionary", "SortedList", "Map", "Lookup"]) => Generic::Dictionary,
        1 if ends(&[
            "List",
            "Set",
            "Queue",
            "Stack",
            "Bag",
            "Array",
            "Collection",
            "Enumerable",
        ]) =>
        {
            Generic::List
        }
        _ => Generic::Other,
    }
}

/// Every type a type name mentions. The outermost collection says how.
fn mentions<'a>(
    name: &'a TypeName,
    outer: Option<(How, Option<&'a TypeName>)>,
    out: &mut Vec<(&'a TypeName, How, Option<&'a TypeName>)>,
) {
    let outer = outer.or_else(|| name.suffix.contains('[').then_some((How::Array, None)));
    let (how, key) = outer.unwrap_or((How::Field, None));
    out.push((name, how, key));
    let kind = generic(name);
    for (at, arg) in name.args.iter().enumerate() {
        let inner = match kind {
            Generic::Dictionary if at == 0 => (How::DictionaryKey, None),
            Generic::Dictionary => (How::DictionaryValue, name.args.first()),
            Generic::List => (How::Element, None),
            Generic::Tuple => (How::Field, None),
            Generic::Other => (How::Argument, None),
        };
        let inner = match (outer, inner.0) {
            (_, How::Argument) | (None, _) => inner,
            (Some(outer), _) => outer,
        };
        mentions(arg, Some(inner), out);
    }
}

fn is_within(ty: &TypeDef, namespaces: &[String]) -> bool {
    let Some(own) = ty.namespace.as_deref() else {
        return false;
    };
    namespaces.iter().any(|wanted| {
        if wanted == GLOBAL {
            return own.is_empty();
        }
        own.strip_prefix(wanted.as_str())
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
    })
}

struct Graph<'a> {
    types: &'a Types,
    query: &'a RefQuery,
    /// What refers to each type.
    edges: HashMap<usize, Vec<Edge>>,
    children: HashMap<usize, Vec<usize>>,
}

impl<'a> Graph<'a> {
    fn new(types: &'a Types, query: &'a RefQuery) -> Self {
        let mut out = Self {
            types,
            query,
            edges: HashMap::new(),
            children: HashMap::new(),
        };
        for (at, ty) in types.types.iter().enumerate() {
            if let Some(parent) = &ty.parent {
                let parent = TypeName::parse(parent);
                if let Some(base) = types.resolve_parent(&parent).filter(|base| *base != at) {
                    out.children.entry(base).or_default().push(at);
                }
                // The base itself is no reference, but what it is a collection of is.
                out.add(at, None, &parent);
            }
            for (field, def) in types.fields[at].iter().enumerate() {
                out.add(at, Some(field), &TypeName::parse(&def.ty));
            }
        }
        out
    }

    fn add(&mut self, owner: usize, field: Option<usize>, name: &TypeName) {
        let mut found = Vec::new();
        mentions(name, None, &mut found);
        for (name, how, key) in found.into_iter().skip(usize::from(field.is_none())) {
            // A type parameter is not the type that happens to have its name.
            if name.args.is_empty() && self.types.params[owner].contains(&name.path) {
                continue;
            }
            let targets = match self.types.resolve(name) {
                Found::One(at) => vec![at],
                Found::Several(several) => several,
                Found::Nothing => continue,
            };
            for target in &targets {
                self.edges.entry(*target).or_default().push(Edge {
                    owner,
                    field,
                    how,
                    key: key.map(TypeName::to_string),
                    ambiguous: targets.len() > 1,
                });
            }
        }
    }

    /// The type and everything that derives from it.
    fn family(&self, at: usize) -> Vec<usize> {
        let mut seen = HashSet::from([at]);
        let mut out = vec![at];
        let mut next = 0;
        while let Some(at) = out.get(next) {
            for child in self.children.get(at).into_iter().flatten() {
                if seen.insert(*child) {
                    out.push(*child);
                }
            }
            next += 1;
        }
        out
    }

    /// What refers to any of these types, in the order of the names of the holders.
    fn holders(&self, targets: &[usize]) -> Vec<&Edge> {
        let mut out: Vec<&Edge> = targets
            .iter()
            .filter_map(|at| self.edges.get(at))
            .flatten()
            .collect();
        out.sort_by_key(|edge| {
            let owner = self.types.get(edge.owner);
            (edge.ambiguous, owner.name.as_str(), edge.field)
        });
        out
    }

    fn is_wanted(&self, edge: &Edge) -> bool {
        let owner = self.types.get(edge.owner);
        (self.query.namespaces.is_empty() || is_within(owner, &self.query.namespaces))
            && !is_within(owner, &self.query.excluded)
    }

    fn is_static(&self, edge: &Edge) -> bool {
        edge.field
            .is_some_and(|field| self.types.fields[edge.owner][field].is_static)
    }

    fn reference(&self, edge: &Edge) -> Reference {
        let owner = self.types.get(edge.owner);
        let field = edge
            .field
            .map(|field| &self.types.fields[edge.owner][field]);
        let ty = field.map(|field| &field.ty).or(owner.parent.as_ref());
        let ty = ty.map_or("", String::as_str);
        let mut shown: String = ty.chars().take(MAX_TYPE_CHARS).collect();
        if shown.len() < ty.len() {
            shown.push_str("...");
        }
        Reference {
            class: owner.name.clone(),
            namespace: owner.namespace.clone().filter(|name| !name.is_empty()),
            field: field.map(|field| field.name.clone()),
            offset: field
                .and_then(|field| field.offset)
                .map(|offset| format!("0x{offset:x}")),
            ty: shown,
            how: edge.how,
            key: edge.key.clone(),
            is_static: self.is_static(edge),
            static_path: field.and_then(|field| field.static_path.clone()),
            inline: edge.how == How::Field
                && field.is_some()
                && self.types.shape(ty).is_some_and(|shape| !shape.reference),
            ambiguous: edge.ambiguous,
        }
    }

    /// The shortest way to the targets from each owner.
    fn chains<'g>(&'g self, at: usize, targets: &[usize]) -> (Vec<Node<'g>>, Vec<Way<'g>>) {
        let mut seen: HashSet<usize> = targets.iter().copied().collect();
        let mut nodes = vec![Node {
            at,
            via: None,
            depth: 0,
        }];
        let mut chains = Vec::new();
        // A static field that has a subclass leads to each of its bases.
        let mut roots = HashSet::new();
        let mut next = 0;
        while next < nodes.len() {
            let (at, depth) = (nodes[next].at, nodes[next].depth);
            // An object of a subclass has the fields of the class too.
            let holders = match depth {
                0 => self.holders(targets),
                _ => self.holders(&self.family(at)),
            };
            let holders: Vec<&Edge> = holders
                .into_iter()
                .filter(|edge| edge.how != How::Argument && self.is_wanted(edge))
                .collect();
            if holders.is_empty() && depth > 0 {
                chains.push((Start::Unreferenced, None, next));
            } else if depth == self.query.depth {
                chains.push((Start::Depth, None, next));
            } else {
                let mut goes_on = false;
                for edge in &holders {
                    if self.is_static(edge) {
                        if roots.insert((edge.owner, edge.field)) {
                            chains.push((Start::Static, Some(*edge), next));
                        }
                        goes_on = true;
                    } else if seen.insert(edge.owner) {
                        nodes.push(Node {
                            at: edge.owner,
                            via: Some((*edge, next)),
                            depth: depth + 1,
                        });
                        goes_on = true;
                    }
                }
                if !goes_on && depth > 0 {
                    let mut along = HashSet::from([at]);
                    let mut node = &nodes[next];
                    while let Some((_, further)) = node.via {
                        node = &nodes[further];
                        along.insert(node.at);
                    }
                    // Otherwise a shorter way through the same owners is already known.
                    if holders.iter().all(|edge| along.contains(&edge.owner)) {
                        chains.push((Start::Cycle, None, next));
                    }
                }
            }
            next += 1;
        }
        chains.sort_by_key(|(start, first, node)| {
            let length = nodes[*node].depth + usize::from(first.is_some());
            (*start != Start::Static, length)
        });
        (nodes, chains)
    }
}

impl Types {
    /// What leads to the type at `at`. For a generic type that is every instance of it.
    pub fn references(&self, at: usize, query: &RefQuery) -> RefReport {
        let graph = Graph::new(self, query);
        let targets = if query.derived {
            graph.family(at)
        } else {
            vec![at]
        };
        let all = graph.holders(&targets);
        let total = all.len();
        let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
        for edge in &all {
            let name = match self.get(edge.owner).namespace.as_deref() {
                Some("") => GLOBAL,
                Some(name) => name,
                None => "unknown",
            };
            *counts.entry(name).or_default() += 1;
        }
        let mut counts: Vec<(&str, usize)> = counts.into_iter().collect();
        counts.sort_by_key(|(_, count)| std::cmp::Reverse(*count));

        let wanted: Vec<&Edge> = all.into_iter().filter(|e| graph.is_wanted(e)).collect();
        let filtered = total - wanted.len();
        let (collections, references): (Vec<&Edge>, Vec<&Edge>) =
            wanted.into_iter().partition(|e| e.how.is_collection());
        let show = |edges: &[&Edge]| -> Vec<Reference> {
            let shown = edges.iter().take(query.limit);
            shown.map(|edge| graph.reference(edge)).collect()
        };

        let (nodes, chains) = graph.chains(at, &targets);
        let owners = chains.iter().take(query.limit).map(|(start, first, node)| {
            let mut path: Vec<Reference> = first.iter().map(|e| graph.reference(e)).collect();
            let mut node = &nodes[*node];
            while let Some((edge, further)) = node.via {
                path.push(graph.reference(edge));
                node = &nodes[further];
            }
            Chain {
                start: *start,
                path,
            }
        });

        let ty = self.get(at);
        RefReport {
            class: Target {
                name: ty.name.clone(),
                kind: kind_text::text(ty.kind),
                namespace: ty.namespace.clone(),
                assembly: ty.assembly.clone(),
                parent: ty.parent.clone().filter(|_| ty.kind == Kind::Class),
            },
            subclasses: targets.len() - 1,
            references: show(&references),
            reference_count: references.len(),
            collections: show(&collections),
            collection_count: collections.len(),
            owners: owners.collect(),
            owner_count: chains.len(),
            by_namespace: counts
                .into_iter()
                .take(MAX_NAMESPACES)
                .map(|(name, count)| (name.to_string(), count))
                .collect(),
            filtered,
            truncated: [references.len(), collections.len(), chains.len()]
                .iter()
                .any(|count| *count > query.limit),
        }
    }
}
