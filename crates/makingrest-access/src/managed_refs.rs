//! Follows the managed references of one object, breadth first, up to a few levels. Every object is
//! inspected at most once, and only counts if it was the same one before and after that.

use crate::managed_snapshot::{PathStep, bridge_failure};
use crate::managed_watch::{WatchEvent, relation};
use crate::roots::MemoryAccess;
use crate::unity::{Lifetime, LifetimeReader, Presence, inspect_managed_object, plausible_pointer};
use makingrest_wbcore::{TypedFailure, WbResult};
use serde::Serialize;
use serde_json::Value;
use std::collections::{HashMap, HashSet};

/// The most references between the first object and one that is listed.
pub const MAX_REF_DEPTH: usize = 4;
/// The most objects of one graph.
pub const MAX_REF_NODES: usize = 64;
/// The most references of one graph.
pub const MAX_REF_EDGES: usize = 256;
/// The most gaps that are listed for one object.
const MAX_GAPS: usize = 16;

/// The managed objects that one leads to, and the references between them.
#[derive(Debug, Clone, Serialize)]
pub struct ManagedRefs {
    pub root: String,
    pub depth: usize,
    /// Whether nothing was left out or failed down to `depth`.
    pub complete: bool,
    /// Whether the limit of nodes or edges left something out.
    pub truncated: bool,
    /// How many objects the edges lead to that are not among the nodes.
    pub nodes_omitted: usize,
    /// How many references of the expanded nodes are not listed. Nodes with the state `edge_limit`
    /// can have more.
    pub edges_omitted: usize,
    /// How many expanded nodes have no native object, so that another one of their class at the
    /// address would not have been noticed.
    pub class_only: usize,
    /// How many nodes have a terminal `error`.
    pub terminal: usize,
    pub nodes: Vec<RefNode>,
    pub edges: Vec<RefEdge>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeState {
    /// Its references are among the edges, except for the `gaps`.
    Expanded,
    /// An array, list or dictionary in a field. The edges of the object with that field have its
    /// items.
    Collection,
    DepthLimit,
    /// It was not inspected, as there was no room for more edges.
    EdgeLimit,
    /// It was not there, or not the same object or in the same scene all the time. It has no edges.
    Terminal,
}

/// An object, which is listed once however many references lead to it.
#[derive(Debug, Clone, Serialize)]
pub struct RefNode {
    #[serde(flatten)]
    pub object: Endpoint,
    /// The fewest references that lead to it from the first object.
    pub depth: usize,
    pub state: NodeState,
    /// What it was when its expansion began.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lifetime: Option<Lifetime>,
    /// Why the lifetime has only the class, if the object may have a native one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lifetime_error: Option<Value>,
    /// Why the lifetime has no scene, if the object should be in one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scene_error: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<Terminal>,
    /// What could not be read, and can have more references. Up to 16 are listed.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub gaps: Vec<Gap>,
    pub gap_count: usize,
}

/// Why an object has no edges.
#[derive(Debug, Clone, Serialize)]
pub struct Terminal {
    /// `ManagedObjectReplaced`, `ManagedObjectMoved`, `ManagedObjectSceneChanged`,
    /// `ManagedObjectDisappeared`, `ManagedObjectNativeNull` or `ManagedObjectUnreadable`.
    pub code: &'static str,
    pub message: &'static str,
    /// What is at the address now, if that is known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub now: Option<Lifetime>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cause: Option<Value>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Gap {
    pub path: Vec<PathStep>,
    pub label: String,
    pub reason: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Endpoint {
    pub address: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub class: Option<String>,
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    pub ty: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub class_error: Option<Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EdgeKind {
    Reference,
    /// To an array, list or dictionary whose items are references of the same source.
    Collection,
}

/// One reference from `source` to `target`.
#[derive(Debug, Clone, Serialize)]
pub struct RefEdge {
    pub source: Endpoint,
    pub target: Endpoint,
    pub kind: EdgeKind,
    /// The fields and items from the source to the reference. The side of a dictionary entry is
    /// `key` or `value`.
    pub path: Vec<PathStep>,
    /// The path as text, such as `squads[2].value.leader`.
    pub label: String,
    /// The reference is in the static storage of a class, which all its objects share.
    #[serde(rename = "static", skip_serializing_if = "is_false")]
    pub is_static: bool,
    /// The limit of nodes left out the target.
    #[serde(skip_serializing_if = "is_false")]
    pub target_omitted: bool,
    /// The target had another class here than in its node.
    #[serde(skip_serializing_if = "is_false")]
    pub target_changed: bool,
}

fn is_false(value: &bool) -> bool {
    !value
}

/// Inspects the object at `object` and those it leads to over fewer than `depth` references, which
/// has to be 1 to [`MAX_REF_DEPTH`]. Only a first object that cannot be identified and a bridge that
/// stops working are errors. Any other failure is one of a node, and leaves the rest as it is.
pub fn managed_refs(root: &dyn MemoryAccess, object: u64, depth: usize) -> WbResult<ManagedRefs> {
    check_ref_depth(depth)?;
    let first = Endpoint {
        address: format!("0x{object:x}"),
        class: None,
        ty: None,
        class_error: None,
    };
    let mut walk = Walk {
        root,
        lifetimes: LifetimeReader::new(root),
        addresses: Vec::new(),
        known: HashMap::new(),
        omitted: HashSet::new(),
        out: ManagedRefs {
            root: first.address.clone(),
            depth,
            complete: false,
            truncated: false,
            nodes_omitted: 0,
            edges_omitted: 0,
            class_only: 0,
            terminal: 0,
            nodes: Vec::new(),
            edges: Vec::new(),
        },
    };
    walk.add_node(object, first, 0, NodeState::DepthLimit);
    // Nodes are added in the order of their depth.
    let mut next = 0;
    while next < walk.out.nodes.len() {
        let node = &mut walk.out.nodes[next];
        if node.state != NodeState::Collection && node.depth < depth {
            if walk.out.edges.len() == MAX_REF_EDGES {
                node.state = NodeState::EdgeLimit;
            } else {
                walk.expand(next)?;
            }
        }
        next += 1;
    }
    Ok(walk.finish())
}

/// Refuses a depth that [`managed_refs`] does not take.
pub fn check_ref_depth(depth: usize) -> WbResult<()> {
    if (1..=MAX_REF_DEPTH).contains(&depth) {
        return Ok(());
    }
    Err(TypedFailure::invalid_argument(
        format!("a depth of {depth} is not between 1 and {MAX_REF_DEPTH}"),
        format!("pass --depth 1 to {MAX_REF_DEPTH}"),
    ))
}

/// What is at an address at one time.
struct Look {
    presence: Presence,
    /// Why a live object is only known by its class.
    metadata_error: Option<Value>,
    scene_error: Option<Value>,
}

struct Walk<'a> {
    root: &'a dyn MemoryAccess,
    lifetimes: LifetimeReader<'a>,
    /// Those of the nodes.
    addresses: Vec<u64>,
    /// The node at each address.
    known: HashMap<u64, usize>,
    omitted: HashSet<u64>,
    out: ManagedRefs,
}

impl Walk<'_> {
    fn add_node(&mut self, address: u64, object: Endpoint, depth: usize, state: NodeState) {
        self.known.insert(address, self.out.nodes.len());
        self.addresses.push(address);
        self.out.nodes.push(RefNode {
            object,
            depth,
            state,
            lifetime: None,
            lifetime_error: None,
            scene_error: None,
            error: None,
            gaps: Vec::new(),
            gap_count: 0,
        });
    }

    fn look(&mut self, address: u64) -> WbResult<Look> {
        let mut presence = self.lifetimes.read(address);
        let scene_error = self.lifetimes.scene_error().cloned();
        let mut metadata_error = None;
        if let Presence::Unreadable(error) = &presence {
            check_bridge(error)?;
            // The object is there, but what its class inherits is not known.
            if matches!(
                error["stage"].as_str(),
                Some("unity_object_class" | "cached_pointer_field")
            ) {
                match self.lifetimes.class_only(address) {
                    Ok(lifetime) => {
                        metadata_error = Some(error.clone());
                        presence = Presence::Live(lifetime);
                    }
                    Err(error) => check_bridge(&error)?,
                }
            }
        }
        Ok(Look {
            presence,
            metadata_error,
            scene_error,
        })
    }

    /// Adds the references of a node, if it is the same object before and after they are read.
    fn expand(&mut self, index: usize) -> WbResult<()> {
        let address = self.addresses[index];
        let before = self.look(address)?;
        let lifetime = match before.presence {
            Presence::Live(lifetime) => lifetime,
            Presence::NativeNull => {
                let message =
                    "the object has no native object: Unity destroyed it or has not made it yet";
                self.end(index, "ManagedObjectNativeNull", message, None, None);
                return Ok(());
            }
            Presence::Unreadable(error) => return self.unreadable(index, error),
        };
        let class = format!("0x{:x}", lifetime.class);
        let expected = &self.out.nodes[index].object.class;
        if expected.as_ref().is_some_and(|expected| *expected != class) {
            let message = "the object has another class than when the reference to it was read";
            let now = Some(lifetime);
            self.end(index, "ManagedObjectReplaced", message, now, None);
            return Ok(());
        }

        let report = inspect_managed_object(self.root, address);
        check_bridge(&report)?;
        if let (Some(_), None) = (&before.metadata_error, report.get("type")) {
            // That is no class at all.
            return self.unreadable(index, report["type_error"].clone());
        }
        let after = self.look(address)?;
        let node = &mut self.out.nodes[index];
        node.lifetime = Some(lifetime);
        node.scene_error = after.scene_error.or(before.scene_error);
        let partly = before.metadata_error.is_some() || after.metadata_error.is_some();
        node.lifetime_error = before.metadata_error.or(after.metadata_error);

        let now = match &after.presence {
            Presence::Live(now) => Some(*now),
            _ => None,
        };
        let inspected = report["class"].as_str();
        let event = match &now {
            // A lifetime without what the class inherits only has the class to compare.
            Some(now) if partly => (now.class != lifetime.class).then_some(WatchEvent::Replaced),
            Some(now) => relation(&lifetime, now),
            None => {
                let scene = lifetime.scene.filter(|_| lifetime.native.is_some());
                let changed =
                    match scene.map(|scene| (scene, self.lifetimes.scene_at(scene.address))) {
                        Some((known, Ok(scene))) => scene != known,
                        Some((_, Err(error))) => {
                            check_bridge(&error)?;
                            false
                        }
                        None => false,
                    };
                Some(match changed {
                    true => WatchEvent::SceneChanged,
                    false => WatchEvent::Disappeared,
                })
            }
        };
        // It can also have been another object just for the inspection.
        let event = event.or(inspected
            .is_some_and(|inspected| inspected != class)
            .then_some(WatchEvent::Replaced));
        if let Some(event) = event {
            let (code, message) = match event {
                WatchEvent::SceneChanged => (
                    "ManagedObjectSceneChanged",
                    "the scene of the object changed during its inspection",
                ),
                WatchEvent::Moved => (
                    "ManagedObjectMoved",
                    "the native object moved during the inspection",
                ),
                WatchEvent::Disappeared => (
                    "ManagedObjectDisappeared",
                    "the object disappeared during its inspection",
                ),
                _ => (
                    "ManagedObjectReplaced",
                    "another object took the address during the inspection",
                ),
            };
            let cause = match after.presence {
                Presence::Unreadable(error) => Some(error),
                _ => None,
            };
            self.end(index, code, message, now, cause);
            return Ok(());
        }

        let mut found = Found::default();
        found.report(&report);
        node_type(&mut self.out.nodes[index].object, class, &report);
        self.commit(index, lifetime, found);
        Ok(())
    }

    /// Adds what was found in a node that stayed the same.
    fn commit(&mut self, index: usize, lifetime: Lifetime, found: Found) {
        let node = &mut self.out.nodes[index];
        node.state = NodeState::Expanded;
        node.gaps = found.gaps;
        node.gap_count = found.gap_count;
        let (source, depth) = (node.object.clone(), node.depth + 1);
        self.out.class_only += usize::from(lifetime.native.is_none());
        for reference in found.references {
            if self.out.edges.len() == MAX_REF_EDGES {
                self.out.edges_omitted += 1;
                continue;
            }
            let target = reference.target;
            if !self.known.contains_key(&target) {
                if self.out.nodes.len() < MAX_REF_NODES {
                    let state = match reference.kind {
                        EdgeKind::Collection => NodeState::Collection,
                        EdgeKind::Reference => NodeState::DepthLimit,
                    };
                    self.add_node(target, reference.endpoint.clone(), depth, state);
                } else {
                    self.omitted.insert(target);
                }
            }
            let node = self.known.get(&target).map(|at| &self.out.nodes[*at]);
            let classes = node.and_then(|node| node.object.class.as_ref());
            let classes = classes.zip(reference.endpoint.class.as_ref());
            self.out.edges.push(RefEdge {
                source: source.clone(),
                target_omitted: node.is_none(),
                target_changed: classes.is_some_and(|(node, here)| node != here),
                target: reference.endpoint,
                kind: reference.kind,
                path: reference.path,
                label: reference.label,
                is_static: reference.is_static,
            });
        }
    }

    /// The first object has to be one. Others can be gone since the reference to them was read.
    fn unreadable(&mut self, index: usize, error: Value) -> WbResult<()> {
        if index == 0 {
            return Err(TypedFailure::new(
                "ManagedObjectUnreadable",
                format!(
                    "the object at {} could not be identified: {error}",
                    self.out.root
                ),
                "check with `makingrest-wb mem unity-managed` that the address is that of a live managed object",
            ));
        }
        let message = "the object could not be identified";
        self.end(index, "ManagedObjectUnreadable", message, None, Some(error));
        Ok(())
    }

    fn end(
        &mut self,
        index: usize,
        code: &'static str,
        message: &'static str,
        now: Option<Lifetime>,
        cause: Option<Value>,
    ) {
        self.out.terminal += 1;
        let node = &mut self.out.nodes[index];
        node.state = NodeState::Terminal;
        node.error = Some(Terminal {
            code,
            message,
            now,
            cause,
        });
    }

    fn finish(mut self) -> ManagedRefs {
        let out = &mut self.out;
        out.nodes_omitted = self.omitted.len();
        let skipped = |node: &RefNode| node.state == NodeState::EdgeLimit;
        out.truncated = out.nodes_omitted + out.edges_omitted > 0 || out.nodes.iter().any(skipped);
        out.complete = !out.truncated
            && out.terminal == 0
            && out.nodes.iter().all(|node| node.gap_count == 0)
            && !out.edges.iter().any(|edge| edge.target_changed);
        self.out
    }
}

/// The class of a node as its own inspection has it.
fn node_type(object: &mut Endpoint, class: String, report: &Value) {
    object.class = Some(class);
    if let Some(ty) = report.get("type") {
        object.ty = Some(ty.clone());
        object.class_error = None;
    } else if let Some(error) = report.get("type_error") {
        object.class_error = Some(error.clone());
    }
}

/// Passes on an error of the bridge itself.
fn check_bridge(report: &Value) -> WbResult<()> {
    match bridge_failure(report) {
        Some((code, message)) => Err(TypedFailure::new(
            code,
            format!("the bridge stopped working while the references were read: {message}"),
            "check the bridge with `makingrest-wb backend probe`, then try again",
        )),
        None => Ok(()),
    }
}

struct Reference {
    target: u64,
    endpoint: Endpoint,
    kind: EdgeKind,
    path: Vec<PathStep>,
    label: String,
    is_static: bool,
}

/// Where a value is in the object.
#[derive(Clone, Default)]
struct Place {
    path: Vec<PathStep>,
    label: String,
    is_static: bool,
}

impl Place {
    fn field(&self, position: usize, field: &Value) -> Self {
        let mut place = self.clone();
        let list = PathStep::Key("fields".into());
        place
            .path
            .push(PathStep::to_element(Some(&list), position, field));
        if !place.label.is_empty() {
            place.label.push('.');
        }
        match (field["name"].as_str(), field["field"].as_str()) {
            (Some(name), _) => place.label.push_str(name),
            (None, Some(address)) => place.label.push_str(&format!("<field {address}>")),
            (None, None) => place.label.push_str(&format!("<field {position}>")),
        }
        place.is_static |= field["placement"] == "static";
        place
    }

    fn item(&self, position: usize, item: &Value) -> Self {
        let mut place = self.clone();
        let list = PathStep::Key("items".into());
        place
            .path
            .push(PathStep::to_element(Some(&list), position, item));
        let index = item["index"].as_u64().unwrap_or(position as u64);
        place.label.push_str(&format!("[{index}]"));
        place
    }

    fn side(&self, side: &str) -> Self {
        let mut place = self.clone();
        place.path.push(PathStep::Key(side.into()));
        place.label.push('.');
        place.label.push_str(side);
        place
    }
}

/// The references in the report on one object, and what the report does not have.
#[derive(Default)]
struct Found {
    references: Vec<Reference>,
    gaps: Vec<Gap>,
    gap_count: usize,
}

impl Found {
    fn report(&mut self, report: &Value) {
        let top = Place::default();
        self.flags(report, &top);
        for class in report["classes"].as_array().into_iter().flatten() {
            if let Some(error) = class.get("fields_error") {
                let mut place = top.clone();
                if let Some(class) = class["class"].as_str() {
                    let class = class.to_string();
                    place.path.push(PathStep::Class { class });
                }
                self.gap(&place, "fields_error", Some(error));
            }
        }
        // The report on an array itself does not have its elements.
        let name = report["type"]["name"].as_str();
        if name.is_some_and(|name| name.ends_with(']')) {
            self.gap(&top, "array_elements_not_read", None);
        }
        self.fields(report, &top);
    }

    fn fields(&mut self, parent: &Value, place: &Place) {
        let fields = parent["fields"].as_array().into_iter().flatten();
        for (position, field) in fields.enumerate() {
            self.slot(field, "value", &place.field(position, field));
        }
    }

    /// The `value` of a field or item, or the `key` of an item, or why there is none.
    fn slot(&mut self, holder: &Value, side: &str, place: &Place) {
        if let Some(value) = holder.get(side) {
            return self.value(value, place);
        }
        let known = if let Some(error) = holder.get(format!("{side}_error")) {
            self.gap(place, &format!("{side}_error"), Some(error));
            error
        } else if let Some(state) = holder[format!("{side}_state")].as_str() {
            // A constant is in no object, and the static fields of an item are not its own.
            if !matches!(state, "literal" | "static") {
                self.gap(place, state, None);
            }
            holder
        } else {
            return;
        };
        for kind in ["array", "list", "dictionary"] {
            if let Some(collection) = known.get(kind) {
                self.reference(collection, EdgeKind::Collection, place);
            }
        }
    }

    fn value(&mut self, value: &Value, place: &Place) {
        if value.get("struct_type").is_some() {
            self.flags(value, place);
            self.fields(value, place);
        } else if let Some(items) = value["items"].as_array() {
            self.reference(value, EdgeKind::Collection, place);
            self.flags(value, place);
            for (position, item) in items.iter().enumerate() {
                let at = place.item(position, item);
                if is_dictionary(value) {
                    for side in ["key", "value"] {
                        self.slot(item, side, &at.side(side));
                    }
                } else {
                    self.slot(item, "value", &at);
                }
            }
        } else if value.get("managed_class").is_some() || value.get("managed_type_error").is_some()
        {
            self.reference(value, EdgeKind::Reference, place);
        }
    }

    fn reference(&mut self, value: &Value, kind: EdgeKind, place: &Place) {
        let address = value["address"].as_str();
        let target = address
            .and_then(|address| address.strip_prefix("0x"))
            .and_then(|digits| u64::from_str_radix(digits, 16).ok());
        let Some((address, target)) = address.zip(target) else {
            return;
        };
        if !plausible_pointer(target) {
            return;
        }
        self.references.push(Reference {
            target,
            endpoint: Endpoint {
                address: address.into(),
                class: value["managed_class"].as_str().map(str::to_string),
                ty: value.get("managed_type").cloned(),
                class_error: value.get("managed_type_error").cloned(),
            },
            kind,
            path: place.path.clone(),
            label: place.label.clone(),
            is_static: place.is_static,
        });
    }

    /// What an object, a struct or a collection says about itself as a whole.
    fn flags(&mut self, value: &Value, place: &Place) {
        for key in ["type_error", "parents_error", "fields_errors"] {
            if let Some(error) = value.get(key) {
                self.gap(place, key, Some(error));
            }
        }
        for key in [
            "parents_truncated",
            "fields_truncated",
            "truncated",
            "scan_truncated",
            "budget_exhausted",
        ] {
            if value[key] == true {
                self.gap(place, key, None);
            }
        }
        // All keys or all values of a dictionary can be of a type that is not supported.
        for side in ["key", "value"] {
            if let Some(state) = value[format!("{side}_state")].as_str() {
                self.gap(&place.side(side), state, None);
            }
        }
    }

    fn gap(&mut self, place: &Place, reason: &str, error: Option<&Value>) {
        self.gap_count += 1;
        if self.gaps.len() < MAX_GAPS {
            self.gaps.push(Gap {
                path: place.path.clone(),
                label: place.label.clone(),
                reason: reason.into(),
                error: error.cloned(),
            });
        }
    }
}

/// Whether a collection is a dictionary, whose items have keys.
fn is_dictionary(value: &Value) -> bool {
    value.get("free_count").is_some()
}
