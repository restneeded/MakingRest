//! Finds how the static fields of the loaded IL2CPP classes lead to one object, breadth first, up to
//! a few references. Nothing else is a root: there are no GC handles, stacks or thread-static fields
//! here, and the heap is not searched, so an object without a path can still be referred to.

use crate::managed_refs::{
    EdgeKind, End, Endpoint, Found, Gap, Sighting, Terminal, Watcher, check_bridge,
    check_ref_depth, node_type, unreadable,
};
use crate::managed_snapshot::PathStep;
use crate::roots::MemoryAccess;
use crate::unity::{Lifetime, ManagedClasses, StaticClasses};
use makingrest_wbcore::{TypedFailure, WbResult};
use serde::Serialize;
use serde_json::Value;
use std::collections::{HashMap, HashSet};

/// The most paths that are listed.
pub const MAX_PATHS: usize = 64;
/// The most objects that are inspected.
pub const MAX_PATH_NODES: usize = 256;
/// The most references that are followed or compared, with those of static fields.
pub const MAX_PATH_EDGES: usize = 512;
/// The most classes whose static fields are inspected.
pub const MAX_PATH_CLASSES: usize = 512;
/// The most gaps, and the most terminal objects, that are listed.
const MAX_LISTED: usize = 64;
/// How many steps are taken to put the paths together. Only many cycles need more than a few.
const MAX_STEPS: usize = 100_000;

/// The only kind of root.
const PROVENANCE: &str = "managed_static";

/// The paths from static fields to one object.
#[derive(Debug, Clone, Serialize)]
pub struct ManagedPaths {
    pub target: PathTarget,
    /// What the roots are: always `managed_static`.
    pub provenance: &'static str,
    pub depth: usize,
    /// Whether nothing that the static fields of the table's classes lead to was left out or failed
    /// down to `depth`. That says nothing about other kinds of roots.
    pub complete: bool,
    /// Whether a limit other than `depth` left something out.
    pub truncated: bool,
    pub classes: ClassCounts,
    /// How many objects were inspected.
    pub visited: usize,
    /// How many objects were not, for the limit of objects or references.
    pub nodes_omitted: usize,
    /// How many objects were not followed as they are `depth` references away.
    pub depth_limited: usize,
    /// How many references were followed or compared.
    pub edges: usize,
    /// How many more the inspected classes and objects have.
    pub edges_omitted: usize,
    /// Whether there are more paths than those listed.
    pub paths_truncated: bool,
    /// How many paths were dropped because the target changed.
    pub paths_discarded: usize,
    /// How many inspected objects have no native object, so that another one of their class at the
    /// address would not have been noticed.
    pub class_only: usize,
    /// How many objects were gone, replaced or in another scene. Up to 64 are `terminals`.
    pub terminal: usize,
    /// What could not be read, and can have more references. Up to 64 are listed.
    pub gap_count: usize,
    pub paths: Vec<ManagedPath>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub terminals: Vec<TerminalObject>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub gaps: Vec<PathGap>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PathTarget {
    #[serde(flatten)]
    pub object: Endpoint,
    /// What it was when the search began.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lifetime: Option<Lifetime>,
    /// Why the lifetime has only the class, if the object may have a native one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lifetime_error: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scene_error: Option<Value>,
    /// Why there are no paths to it: it was not there, or not the same all the time.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<Terminal>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct ClassCounts {
    /// How many classes of the table were found.
    pub loaded: usize,
    /// How many of them have static storage.
    pub with_statics: usize,
    pub inspected: usize,
    /// How many with static storage were not inspected.
    pub omitted: usize,
    /// Whether the table has more loaded classes than are read.
    pub truncated: bool,
}

/// One way from a static field to the target.
#[derive(Debug, Clone, Serialize)]
pub struct ManagedPath {
    pub provenance: &'static str,
    /// The class that declares the static field.
    pub root: Endpoint,
    /// The name of the class, then the labels of all hops, such as `Game.Units.all[2] -> leader`.
    pub label: String,
    /// The first is from the static field, and the last to the target.
    pub hops: Vec<PathHop>,
}

/// One reference of a path.
#[derive(Debug, Clone, Serialize)]
pub struct PathHop {
    /// The object with the reference. The first hop has none, as it is from the class.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<Endpoint>,
    pub target: Endpoint,
    pub kind: EdgeKind,
    /// The fields and items from the source, or from the class, to the reference.
    pub path: Vec<PathStep>,
    pub label: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct TerminalObject {
    #[serde(flatten)]
    pub object: Endpoint,
    /// The fewest references that lead to it from a static field.
    pub depth: usize,
    pub error: Terminal,
}

#[derive(Debug, Clone, Serialize)]
pub struct PathGap {
    /// The object or class that has the gap, if it is not one of the table of classes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<Endpoint>,
    #[serde(flatten)]
    pub gap: Gap,
}

/// Searches for the object at `target` over up to `depth` references from a static field, which has
/// to be 1 to [`crate::managed_refs::MAX_REF_DEPTH`]. Only a target that cannot be identified, a
/// runtime without a usable table of classes and a bridge that stops working are errors.
pub fn managed_paths(root: &dyn MemoryAccess, target: u64, depth: usize) -> WbResult<ManagedPaths> {
    check_ref_depth(depth)?;
    let mut out = ManagedPaths {
        target: PathTarget {
            object: endpoint(target),
            lifetime: None,
            lifetime_error: None,
            scene_error: None,
            error: None,
        },
        provenance: PROVENANCE,
        depth,
        complete: false,
        truncated: false,
        classes: ClassCounts::default(),
        visited: 0,
        nodes_omitted: 0,
        depth_limited: 0,
        edges: 0,
        edges_omitted: 0,
        paths_truncated: false,
        paths_discarded: 0,
        class_only: 0,
        terminal: 0,
        gap_count: 0,
        paths: Vec::new(),
        terminals: Vec::new(),
        gaps: Vec::new(),
    };
    let mut watcher = Watcher::new(root);
    let before = match watcher.look(target)? {
        Ok(before) => before,
        Err(End::Unreadable(error)) => return Err(unreadable(target, &error)),
        Err(End::Terminal(error)) => {
            out.target.error = Some(error);
            return Ok(out);
        }
    };
    let class = before.lifetime.class;
    let classes = match ManagedClasses::locate(root, class) {
        Ok(classes) => classes,
        Err(error) => {
            check_bridge(&error)?;
            // Not every failed read is in the error, but a bridge that stopped fails here too.
            let _ = watcher.look(target)?;
            return Err(TypedFailure::new(
                "ManagedClassesUnavailable",
                format!("the loaded classes of the runtime could not be found: {error}"),
                "this needs GameAssembly.dll with metadata version 27 to 31, and an object with two classes that are not generic, such as its own and System.Object; otherwise use `makingrest-wb mem unity-refs` from a known object instead",
            ));
        }
    };
    let object = &mut out.target.object;
    object.class = Some(format!("0x{class:x}"));
    match classes.identity(class) {
        Ok(identity) => object.ty = Some(identity),
        Err(error) => {
            check_bridge(&error)?;
            object.class_error = Some(error);
        }
    }
    out.target.lifetime = Some(before.lifetime);
    out.target.lifetime_error = before.metadata_error.clone();
    out.target.scene_error = before.scene_error.clone();

    let goal = Node {
        object: out.target.object.clone(),
        address: target,
        depth: 0,
        kind: EdgeKind::Reference,
        edges: Vec::new(),
    };
    let mut search = Search {
        watcher,
        classes,
        before,
        nodes: vec![goal],
        known: HashMap::from([(target, GOAL)]),
        roots: Vec::new(),
        out,
    };
    // `true` is that the target changed, after which nothing counts.
    let changed = search.statics()? || search.objects()?;
    search.list_paths();
    if !changed {
        search.target_changed()?;
    }
    Ok(search.finish())
}

fn endpoint(address: u64) -> Endpoint {
    Endpoint {
        address: format!("0x{address:x}"),
        class: None,
        ty: None,
        class_error: None,
    }
}

/// The node of the target, which is never expanded.
const GOAL: usize = 0;

/// An object that something leads to.
struct Node {
    object: Endpoint,
    address: u64,
    /// The fewest references that lead to it, with the one of a static field.
    depth: usize,
    kind: EdgeKind,
    /// The references to other nodes.
    edges: Vec<Edge>,
}

struct Edge {
    to: usize,
    target: Endpoint,
    kind: EdgeKind,
    path: Vec<PathStep>,
    label: String,
}

struct Search<'a> {
    watcher: Watcher<'a>,
    classes: ManagedClasses<'a>,
    /// The target when the search began.
    before: Sighting,
    /// In the order of their depth, after the target.
    nodes: Vec<Node>,
    /// The node at each address.
    known: HashMap<u64, usize>,
    /// The classes with references in their static fields.
    roots: Vec<(Endpoint, Vec<Edge>)>,
    out: ManagedPaths,
}

impl Search<'_> {
    /// Whether the target is not the object it was, which is then its error.
    fn target_changed(&mut self) -> WbResult<bool> {
        let now = self.watcher.look(self.nodes[GOAL].address)?;
        self.out.target.error = self.watcher.change(&self.before, &now)?;
        Ok(self.out.target.error.is_some())
    }

    /// Adds the references in static fields.
    fn statics(&mut self) -> WbResult<bool> {
        let StaticClasses {
            classes,
            loaded,
            errors,
            truncated,
        } = self.classes.with_statics();
        for error in errors {
            check_bridge(&error)?;
            self.gap(None, no_class(error));
        }
        self.out.classes = ClassCounts {
            loaded,
            with_statics: classes.len(),
            inspected: 0,
            omitted: 0,
            truncated,
        };
        for class in classes {
            if self.out.edges == MAX_PATH_EDGES || self.out.classes.inspected == MAX_PATH_CLASSES {
                break;
            }
            self.out.classes.inspected += 1;
            let report = self.classes.inspect_statics(class);
            check_bridge(&report)?;
            let mut source = endpoint(class);
            node_type(&mut source, &report);
            let (edges, met) = self.edges(&source, Found::own(&report), 1);
            if !edges.is_empty() {
                self.roots.push((source, edges));
            }
            if met && self.target_changed()? {
                return Ok(true);
            }
        }
        let counts = &mut self.out.classes;
        counts.omitted = counts.with_statics - counts.inspected;
        Ok(false)
    }

    /// Adds the references of the objects that static fields lead to.
    fn objects(&mut self) -> WbResult<bool> {
        let mut next = GOAL + 1;
        while next < self.nodes.len() {
            let node = &self.nodes[next];
            // The items of a collection are references of the object that has it.
            if node.kind == EdgeKind::Collection {
            } else if node.depth == self.out.depth {
                self.out.depth_limited += 1;
            } else if self.out.visited == MAX_PATH_NODES || self.out.edges == MAX_PATH_EDGES {
                self.out.nodes_omitted += 1;
            } else if self.expand(next)? {
                return Ok(true);
            }
            next += 1;
        }
        Ok(false)
    }

    fn expand(&mut self, index: usize) -> WbResult<bool> {
        self.out.visited += 1;
        let node = &self.nodes[index];
        let (address, depth) = (node.address, node.depth);
        let mut object = node.object.clone();
        let classes = &mut self.classes;
        let inspected = self.watcher.inspect(address, object.class.as_deref(), || {
            classes.inspect_instance(address)
        })?;
        let report = match inspected.report {
            Ok(report) => report,
            Err(end) => {
                self.out.terminal += 1;
                if self.out.terminals.len() < MAX_LISTED {
                    self.out.terminals.push(TerminalObject {
                        object,
                        depth,
                        error: end.terminal(),
                    });
                }
                return Ok(false);
            }
        };
        let native = inspected.lifetime.and_then(|lifetime| lifetime.native);
        self.out.class_only += usize::from(native.is_none());
        node_type(&mut object, &report);
        let (edges, met) = self.edges(&object, Found::own(&report), depth + 1);
        let node = &mut self.nodes[index];
        node.object = object;
        node.edges = edges;
        Ok(met && self.target_changed()?)
    }

    /// The references of one class or object, whose targets become nodes at `depth`. Also whether
    /// one of them is at the address of the target.
    fn edges(&mut self, source: &Endpoint, found: Found, depth: usize) -> (Vec<Edge>, bool) {
        // Not all gaps are listed there either.
        self.out.gap_count += found.gap_count - found.gaps.len();
        for gap in found.gaps {
            self.gap(Some(source), gap);
        }
        let mut edges = Vec::new();
        let mut met = false;
        for reference in found.references {
            if self.out.edges == MAX_PATH_EDGES {
                self.out.edges_omitted += 1;
                continue;
            }
            self.out.edges += 1;
            let to = *self.known.entry(reference.target).or_insert_with(|| {
                self.nodes.push(Node {
                    object: reference.endpoint.clone(),
                    address: reference.target,
                    depth,
                    kind: reference.kind,
                    edges: Vec::new(),
                });
                self.nodes.len() - 1
            });
            if to == GOAL {
                met = true;
                // The address alone does not make it the target. The rest of its identity is checked
                // once for all references of the source.
                if reference.endpoint.class != self.out.target.object.class {
                    let gap = Gap {
                        path: reference.path,
                        label: reference.label,
                        reason: "target_class_differs".into(),
                        error: reference.endpoint.class_error,
                    };
                    self.gap(Some(source), gap);
                    continue;
                }
            }
            edges.push(Edge {
                to,
                target: reference.endpoint,
                kind: reference.kind,
                path: reference.path,
                label: reference.label,
            });
        }
        (edges, met)
    }

    fn gap(&mut self, source: Option<&Endpoint>, gap: Gap) {
        self.out.gap_count += 1;
        if self.out.gaps.len() < MAX_LISTED {
            self.out.gaps.push(PathGap {
                source: source.cloned(),
                gap,
            });
        }
    }

    /// Puts the paths together, the shorter ones first and otherwise in the order of the roots and
    /// of their fields. No path has an object twice.
    fn list_paths(&mut self) {
        // The nodes that lead to the target over exactly this many references.
        let mut leads = vec![HashSet::from([GOAL])];
        for length in 1..self.out.depth {
            let on_way = |edge: &Edge| leads[length - 1].contains(&edge.to);
            let nodes = self.nodes.iter().enumerate();
            let next = nodes
                .filter(|(_, node)| node.edges.iter().any(on_way))
                .map(|(index, _)| index)
                .collect();
            leads.push(next);
        }
        let mut listing = Listing {
            nodes: &self.nodes,
            leads: &leads,
            steps: 0,
            full: false,
            paths: Vec::new(),
        };
        for length in 0..self.out.depth {
            for (class, edges) in &self.roots {
                listing.follow(class, edges, length, &mut Vec::new());
            }
        }
        self.out.paths_truncated = listing.full;
        self.out.paths = listing.paths;
    }

    fn finish(mut self) -> ManagedPaths {
        let out = &mut self.out;
        if out.target.error.is_some() {
            out.paths_discarded = out.paths.len();
            out.paths.clear();
        }
        out.truncated = out.classes.truncated
            || out.paths_truncated
            || out.classes.omitted + out.nodes_omitted + out.edges_omitted > 0;
        out.complete =
            !out.truncated && out.target.error.is_none() && out.terminal == 0 && out.gap_count == 0;
        self.out
    }
}

/// A gap of the table of classes.
fn no_class(error: Value) -> Gap {
    Gap {
        path: Vec::new(),
        label: String::new(),
        reason: "class_unavailable".into(),
        error: Some(error),
    }
}

struct Listing<'a> {
    nodes: &'a [Node],
    leads: &'a [HashSet<usize>],
    steps: usize,
    /// A limit was reached.
    full: bool,
    paths: Vec<ManagedPath>,
}

impl<'a> Listing<'a> {
    /// Adds the paths over `edges` that have `left` more references after that.
    fn follow(
        &mut self,
        class: &Endpoint,
        edges: &'a [Edge],
        left: usize,
        taken: &mut Vec<&'a Edge>,
    ) {
        for edge in edges {
            if self.full {
                return;
            }
            if !self.leads[left].contains(&edge.to) || taken.iter().any(|old| old.to == edge.to) {
                continue;
            }
            self.steps += 1;
            if self.steps > MAX_STEPS || (left == 0 && self.paths.len() == MAX_PATHS) {
                self.full = true;
                return;
            }
            taken.push(edge);
            if left == 0 {
                let path = self.path(class, taken);
                self.paths.push(path);
            } else {
                self.follow(class, &self.nodes[edge.to].edges, left - 1, taken);
            }
            taken.pop();
        }
    }

    fn path(&self, class: &Endpoint, edges: &[&Edge]) -> ManagedPath {
        let name = |key: &str| {
            let ty = class.ty.as_ref()?;
            ty[key].as_str().filter(|name| !name.is_empty())
        };
        let mut label = match (name("namespace"), name("name")) {
            (Some(namespace), Some(name)) => format!("{namespace}.{name}"),
            (_, Some(name)) => name.to_string(),
            _ => format!("<class {}>", class.address),
        };
        let mut hops: Vec<PathHop> = Vec::new();
        let mut source = None;
        for edge in edges {
            label.push_str(if hops.is_empty() { "." } else { " -> " });
            label.push_str(&edge.label);
            hops.push(PathHop {
                source: source.take(),
                target: edge.target.clone(),
                kind: edge.kind,
                path: edge.path.clone(),
                label: edge.label.clone(),
            });
            source = Some(self.nodes[edge.to].object.clone());
        }
        ManagedPath {
            provenance: PROVENANCE,
            root: class.clone(),
            label,
            hops,
        }
    }
}
