//! Imports a recorded timeline of Unreal replication and joins it to live objects by their NetID.
//!
//! Only the two fixture forms below are read, one of JSON and one binary. Real Networking Insights
//! traces (`.utrace`) are not. Payloads are never decoded: an event has the length, hash and first
//! bytes of its payload, and nothing here says what an object looks like or where it is.
//!
//! A NetID is used again after a respawn, and only its generation tells the two apart. So an event
//! belongs to a NetID with its generation, and the latest generation ends all earlier ones.
//!
//! The binary form is little endian. Its header is the magic `MRREPL01` and the `u32` number of
//! packets. Each packet is a `u64` timestamp, the `u64` NetID, the `u32` generation, a `u8` kind (1
//! property, 2 RPC), a `u8` that is 1 if the packet is truncated, the `u16` length of the path and
//! the `u32` length of the payload, then the path and the payload. Lengths are of the bytes that are
//! there. In a truncated packet, 0 is a NetID, generation, kind or path that was lost.

use crate::unreal_object::{Address, UnrealClass, UnrealObject};
use makingrest_wbcore::ids::{hex, unhex};
use makingrest_wbcore::{TypedFailure, WbResult};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};

/// Schema of the JSON form.
pub const REPLICATION_SCHEMA: u32 = 1;
pub const REPLICATION_MAGIC: &[u8; 8] = b"MRREPL01";
/// The most bytes of a recording.
pub const MAX_REPLICATION_BYTES: usize = 16 << 20;
pub const MAX_REPLICATION_PACKETS: usize = 1 << 16;
/// The most bytes of one payload. A recording with a larger one is refused.
pub const MAX_REPLICATION_PAYLOAD: usize = 1 << 16;
pub const MAX_REPLICATION_PATH: usize = 512;
/// How many bytes of a payload are shown.
pub const REPLICATION_PREVIEW: usize = 32;
/// The most objects of one join.
pub const MAX_REPLICATION_OBJECTS: usize = 4096;
/// The most events that one object can list.
pub const MAX_OBJECT_EVENTS: usize = 256;
/// The most partial packets and unmatched identities that a report lists.
pub const MAX_REPLICATION_LISTED: usize = 256;

/// The bytes of a packet before its path.
const PACKET_HEADER: usize = 28;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplicationKind {
    Property,
    Rpc,
}

/// Who a NetID was at one time. Both numbers are never 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
pub struct NetIdentity {
    pub net_id: u64,
    pub generation: u32,
}

/// What is kept of a payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PayloadSummary {
    pub len: usize,
    /// Of all `len` bytes.
    pub sha256: String,
    /// The first bytes in hexadecimal, up to [`REPLICATION_PREVIEW`] of them.
    pub preview: String,
    pub preview_truncated: bool,
}

impl PayloadSummary {
    fn of(bytes: &[u8]) -> Self {
        let shown = bytes.len().min(REPLICATION_PREVIEW);
        Self {
            len: bytes.len(),
            sha256: hex(&Sha256::digest(bytes)),
            preview: hex(&bytes[..shown]),
            preview_truncated: shown < bytes.len(),
        }
    }
}

/// One complete packet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReplicationEvent {
    /// Its place in the recording.
    pub packet: usize,
    pub timestamp_us: u64,
    #[serde(flatten)]
    pub identity: NetIdentity,
    pub kind: ReplicationKind,
    /// The property or function in the schema.
    pub path: String,
    pub payload: PayloadSummary,
}

/// A truncated packet. It is no event, and what was lost of it is null.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PartialPacket {
    pub packet: usize,
    pub timestamp_us: u64,
    pub net_id: Option<u64>,
    pub generation: Option<u32>,
    pub kind: Option<ReplicationKind>,
    /// This can be cut too.
    pub path: Option<String>,
    /// Of the bytes that are there, not of the whole payload.
    pub captured: PayloadSummary,
}

impl PartialPacket {
    fn identity(&self) -> Option<NetIdentity> {
        Some(NetIdentity {
            net_id: self.net_id?,
            generation: self.generation?,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplicationFormat {
    SyntheticJson,
    SyntheticBinary,
}

/// Where the events of a report are from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReplicationProvenance {
    pub format: ReplicationFormat,
    /// Of the whole recording.
    pub sha256: String,
    pub packets: usize,
}

/// A checked recording, with its packets in the order of time. Made by
/// [`parse_replication_json`] or [`parse_replication_binary`].
#[derive(Debug, Clone)]
pub struct ReplicationTimeline {
    provenance: ReplicationProvenance,
    events: Vec<ReplicationEvent>,
    partials: Vec<PartialPacket>,
}

impl ReplicationTimeline {
    pub fn provenance(&self) -> &ReplicationProvenance {
        &self.provenance
    }

    pub fn events(&self) -> &[ReplicationEvent] {
        &self.events
    }

    pub fn partials(&self) -> &[PartialPacket] {
        &self.partials
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct JsonRecording {
    schema: u32,
    packets: Vec<JsonPacket>,
}

/// Only a truncated packet can leave out what is optional here.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct JsonPacket {
    timestamp_us: u64,
    net_id: Option<u64>,
    generation: Option<u32>,
    kind: Option<ReplicationKind>,
    path: Option<String>,
    /// In hexadecimal.
    payload: Option<String>,
    truncated: bool,
}

/// A packet of either form, before it is checked.
struct RawPacket<'a> {
    timestamp_us: u64,
    net_id: Option<u64>,
    generation: Option<u32>,
    kind: Option<ReplicationKind>,
    path: Option<String>,
    payload: Option<&'a [u8]>,
    truncated: bool,
}

pub fn parse_replication_json(bytes: &[u8]) -> WbResult<ReplicationTimeline> {
    check_size(bytes)?;
    let recording: JsonRecording =
        serde_json::from_slice(bytes).map_err(|e| invalid(format!("it does not parse: {e}")))?;
    if recording.schema != REPLICATION_SCHEMA {
        return Err(invalid(format!(
            "schema {} is not {REPLICATION_SCHEMA}",
            recording.schema
        )));
    }
    let mut builder = Builder::new(recording.packets.len())?;
    for packet in recording.packets {
        let at = builder.packets;
        let payload = packet
            .payload
            .map(|text| {
                if text.len() > 2 * MAX_REPLICATION_PAYLOAD {
                    return Err(too_long(at, "payload", MAX_REPLICATION_PAYLOAD));
                }
                if !text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                    return Err(bad_packet(at, "its payload is not hexadecimal"));
                }
                unhex(&text).map_err(|e| bad_packet(at, &e))
            })
            .transpose()?;
        builder.push(RawPacket {
            timestamp_us: packet.timestamp_us,
            net_id: packet.net_id,
            generation: packet.generation,
            kind: packet.kind,
            path: packet.path,
            payload: payload.as_deref(),
            truncated: packet.truncated,
        })?;
    }
    Ok(builder.finish(ReplicationFormat::SyntheticJson, bytes))
}

pub fn parse_replication_binary(bytes: &[u8]) -> WbResult<ReplicationTimeline> {
    check_size(bytes)?;
    let mut input = Input(bytes);
    if input.take(REPLICATION_MAGIC.len())? != REPLICATION_MAGIC {
        return Err(invalid("it does not start with `MRREPL01`".into()));
    }
    let count = input.u32()? as usize;
    let mut builder = Builder::new(count)?;
    if count > input.0.len() / PACKET_HEADER {
        return Err(invalid(format!("it is too short for {count} packets")));
    }
    for at in 0..count {
        let timestamp_us = input.u64()?;
        let net_id = input.u64()?;
        let generation = input.u32()?;
        let kind = match input.u8()? {
            0 => None,
            1 => Some(ReplicationKind::Property),
            2 => Some(ReplicationKind::Rpc),
            other => return Err(bad_packet(at, &format!("its kind {other} is not known"))),
        };
        let truncated = match input.u8()? {
            0 => false,
            1 => true,
            other => {
                return Err(bad_packet(
                    at,
                    &format!("its truncated flag is {other}, not 0 or 1"),
                ));
            }
        };
        let path_len = usize::from(input.u16()?);
        let payload_len = input.u32()? as usize;
        // Before the bytes are looked at.
        if path_len > MAX_REPLICATION_PATH {
            return Err(too_long(at, "path", MAX_REPLICATION_PATH));
        }
        if payload_len > MAX_REPLICATION_PAYLOAD {
            return Err(too_long(at, "payload", MAX_REPLICATION_PAYLOAD));
        }
        let path = std::str::from_utf8(input.take(path_len)?)
            .map_err(|_| bad_packet(at, "its path is not UTF-8"))?;
        let payload = input.take(payload_len)?;
        builder.push(RawPacket {
            timestamp_us,
            net_id: (net_id != 0).then_some(net_id),
            generation: (generation != 0).then_some(generation),
            kind,
            path: (!path.is_empty()).then(|| path.to_string()),
            payload: Some(payload),
            truncated,
        })?;
    }
    if !input.0.is_empty() {
        return Err(invalid(format!(
            "there are {} bytes after the last packet",
            input.0.len()
        )));
    }
    Ok(builder.finish(ReplicationFormat::SyntheticBinary, bytes))
}

struct Input<'a>(&'a [u8]);

impl<'a> Input<'a> {
    fn take(&mut self, len: usize) -> WbResult<&'a [u8]> {
        let (taken, rest) = self
            .0
            .split_at_checked(len)
            .ok_or_else(|| invalid("it ends inside its header or a packet".into()))?;
        self.0 = rest;
        Ok(taken)
    }

    fn array<const N: usize>(&mut self) -> WbResult<[u8; N]> {
        Ok(self.take(N)?.try_into().unwrap())
    }

    fn u8(&mut self) -> WbResult<u8> {
        Ok(self.array::<1>()?[0])
    }

    fn u16(&mut self) -> WbResult<u16> {
        self.array().map(u16::from_le_bytes)
    }

    fn u32(&mut self) -> WbResult<u32> {
        self.array().map(u32::from_le_bytes)
    }

    fn u64(&mut self) -> WbResult<u64> {
        self.array().map(u64::from_le_bytes)
    }
}

/// Checks the packets of both forms in the same way.
struct Builder {
    packets: usize,
    last_us: u64,
    events: Vec<ReplicationEvent>,
    partials: Vec<PartialPacket>,
}

impl Builder {
    fn new(count: usize) -> WbResult<Self> {
        if count > MAX_REPLICATION_PACKETS {
            return Err(invalid(format!(
                "it has {count} packets, over {MAX_REPLICATION_PACKETS}"
            )));
        }
        Ok(Self {
            packets: 0,
            last_us: 0,
            events: Vec::new(),
            partials: Vec::new(),
        })
    }

    fn push(&mut self, raw: RawPacket) -> WbResult<()> {
        let packet = self.packets;
        if raw.timestamp_us < self.last_us {
            return Err(bad_packet(packet, "it is earlier than the one before it"));
        }
        if raw.net_id == Some(0) || raw.generation == Some(0) {
            return Err(bad_packet(packet, "its NetID or generation is 0"));
        }
        if let Some(path) = &raw.path {
            if path.len() > MAX_REPLICATION_PATH {
                return Err(too_long(packet, "path", MAX_REPLICATION_PATH));
            }
            if path.trim().is_empty() || path.chars().any(char::is_control) {
                return Err(bad_packet(
                    packet,
                    "its path is empty or has control characters",
                ));
            }
        }
        self.packets += 1;
        self.last_us = raw.timestamp_us;
        if raw.truncated {
            self.partials.push(PartialPacket {
                packet,
                timestamp_us: raw.timestamp_us,
                net_id: raw.net_id,
                generation: raw.generation,
                kind: raw.kind,
                path: raw.path,
                captured: PayloadSummary::of(raw.payload.unwrap_or_default()),
            });
            return Ok(());
        }
        let (Some(net_id), Some(generation), Some(kind), Some(path), Some(payload)) =
            (raw.net_id, raw.generation, raw.kind, raw.path, raw.payload)
        else {
            return Err(bad_packet(
                packet,
                "it lacks a NetID, generation, kind, path or payload and is not truncated",
            ));
        };
        self.events.push(ReplicationEvent {
            packet,
            timestamp_us: raw.timestamp_us,
            identity: NetIdentity { net_id, generation },
            kind,
            path,
            payload: PayloadSummary::of(payload),
        });
        Ok(())
    }

    fn finish(self, format: ReplicationFormat, bytes: &[u8]) -> ReplicationTimeline {
        ReplicationTimeline {
            provenance: ReplicationProvenance {
                format,
                sha256: hex(&Sha256::digest(bytes)),
                packets: self.packets,
            },
            events: self.events,
            partials: self.partials,
        }
    }
}

fn check_size(bytes: &[u8]) -> WbResult<()> {
    if bytes.len() <= MAX_REPLICATION_BYTES {
        return Ok(());
    }
    Err(invalid(format!(
        "it has {} bytes, over {MAX_REPLICATION_BYTES}",
        bytes.len()
    )))
}

fn too_long(packet: usize, what: &str, most: usize) -> TypedFailure {
    bad_packet(packet, &format!("its {what} has over {most} bytes"))
}

fn bad_packet(packet: usize, message: &str) -> TypedFailure {
    invalid(format!("packet {packet} is wrong: {message}"))
}

fn invalid(message: String) -> TypedFailure {
    TypedFailure::new(
        "ReplicationTimelineInvalid",
        format!("the replication timeline is not valid: {message}"),
        "correct or record the timeline again; nothing of it was used",
    )
}

/// A live object and the NetID that it had when it was inspected. An [`UnrealObject`] does not know
/// its NetID, so the caller has to read both, and the generation, from the same target.
#[derive(Debug, Clone, Copy)]
pub struct NetObject<'a> {
    pub identity: NetIdentity,
    /// When the object was inspected, by the clock of the recording.
    pub observed_us: u64,
    pub object: &'a UnrealObject,
}

#[derive(Debug, Clone, Copy)]
pub struct ReplicationJoinOptions {
    /// The present, by the clock of the recording.
    pub now_us: u64,
    /// How old an event or an inspection can be and still be recent.
    pub recent_us: u64,
    /// How many events each object lists, up to [`MAX_OBJECT_EVENTS`]. The latest are kept.
    pub max_events: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplicationState {
    /// This generation was replicated recently.
    Recent,
    /// The object is in memory, but no complete packet of its generation is recent.
    Dormant,
    /// A later generation has its NetID, so the object is no longer who it was.
    Superseded,
    /// The object was inspected too long ago to be taken for the current one.
    StaleObject,
}

/// The identity of the object that was joined, with nothing of its properties.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ReplicatedObject {
    pub address: Address,
    pub index: u32,
    pub name: String,
    pub class: UnrealClass,
}

#[derive(Debug, Clone, Serialize)]
pub struct ObjectReplication {
    #[serde(flatten)]
    pub identity: NetIdentity,
    pub object: ReplicatedObject,
    pub observed_us: u64,
    pub state: ReplicationState,
    /// The latest generation of the NetID in the recording and among the objects.
    pub latest_generation: u32,
    /// The latest event of this generation, also if it is not recent, and how long ago it was.
    pub last_event_us: Option<u64>,
    pub age_us: Option<u64>,
    /// The recent events in the order of time. Empty unless the state is `recent`.
    pub events: Vec<ReplicationEvent>,
    /// Recent events that are not listed because of the limit.
    pub events_omitted: usize,
    /// Events of this generation that are too old to be joined.
    pub stale_events: usize,
    /// Recent truncated packets of this generation. With any, a dormant object may not be dormant.
    pub recent_partials: usize,
}

/// An identity of the recording that none of the objects has.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UnmatchedIdentity {
    #[serde(flatten)]
    pub identity: NetIdentity,
    pub events: usize,
    pub last_event_us: u64,
    /// Whether a later generation has the NetID.
    pub superseded: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ReplicationReport {
    pub provenance: ReplicationProvenance,
    pub now_us: u64,
    pub recent_us: u64,
    /// In the order they were given.
    pub objects: Vec<ObjectReplication>,
    /// Up to [`MAX_REPLICATION_LISTED`] of `unmatched_count`.
    pub unmatched: Vec<UnmatchedIdentity>,
    pub unmatched_count: usize,
    /// The latest truncated packets, up to [`MAX_REPLICATION_LISTED`] of `partial_count`.
    pub partials: Vec<PartialPacket>,
    pub partial_count: usize,
}

/// Joins the recording to the objects. Events go to an object only if they have its NetID and
/// generation and are recent, and if no later generation is known.
pub fn join_replication(
    timeline: &ReplicationTimeline,
    objects: &[NetObject],
    options: ReplicationJoinOptions,
) -> WbResult<ReplicationReport> {
    check_join(timeline, objects, options)?;
    let recent = |at: u64| options.now_us - at <= options.recent_us;

    // A truncated packet is no event, but a generation that is left in it still ends earlier ones.
    let mut latest: HashMap<u64, u32> = HashMap::new();
    let identities = timeline.events.iter().map(|event| event.identity);
    let partials = timeline.partials.iter().filter_map(PartialPacket::identity);
    let given = objects.iter().map(|object| object.identity);
    for identity in identities.chain(partials).chain(given) {
        let generation = latest.entry(identity.net_id).or_default();
        *generation = identity.generation.max(*generation);
    }

    let mut events: BTreeMap<NetIdentity, Vec<&ReplicationEvent>> = BTreeMap::new();
    for event in &timeline.events {
        events.entry(event.identity).or_default().push(event);
    }
    let mut recent_partials: HashMap<NetIdentity, usize> = HashMap::new();
    for partial in timeline.partials.iter().filter(|p| recent(p.timestamp_us)) {
        if let Some(identity) = partial.identity() {
            *recent_partials.entry(identity).or_default() += 1;
        }
    }

    let joined = objects.iter().map(|given| {
        let own = events.remove(&given.identity).unwrap_or_default();
        let last_event_us = own.last().map(|event| event.timestamp_us);
        let latest_generation = latest[&given.identity.net_id];
        let state = if given.identity.generation < latest_generation {
            ReplicationState::Superseded
        } else if !recent(given.observed_us) {
            ReplicationState::StaleObject
        } else if last_event_us.is_some_and(recent) {
            ReplicationState::Recent
        } else {
            ReplicationState::Dormant
        };
        // The events are in the order of time.
        let stale_events = own.partition_point(|event| !recent(event.timestamp_us));
        let fresh = match state {
            ReplicationState::Recent => &own[stale_events..],
            _ => &[],
        };
        let events_omitted = fresh.len().saturating_sub(options.max_events);
        ObjectReplication {
            identity: given.identity,
            object: ReplicatedObject {
                address: given.object.address,
                index: given.object.index,
                name: given.object.name.clone(),
                class: given.object.class.clone(),
            },
            observed_us: given.observed_us,
            state,
            latest_generation,
            last_event_us,
            age_us: last_event_us.map(|at| options.now_us - at),
            events: fresh[events_omitted..].iter().copied().cloned().collect(),
            events_omitted,
            stale_events,
            recent_partials: recent_partials.get(&given.identity).copied().unwrap_or(0),
        }
    });
    let joined = joined.collect();

    // What is left has no object.
    let unmatched_count = events.len();
    let unmatched = events
        .iter()
        .take(MAX_REPLICATION_LISTED)
        .map(|(&identity, events)| UnmatchedIdentity {
            identity,
            events: events.len(),
            last_event_us: events[events.len() - 1].timestamp_us,
            superseded: identity.generation < latest[&identity.net_id],
        })
        .collect();
    let partial_count = timeline.partials.len();
    let listed = partial_count.saturating_sub(MAX_REPLICATION_LISTED);
    Ok(ReplicationReport {
        provenance: timeline.provenance.clone(),
        now_us: options.now_us,
        recent_us: options.recent_us,
        objects: joined,
        unmatched,
        unmatched_count,
        partials: timeline.partials[listed..].to_vec(),
        partial_count,
    })
}

fn check_join(
    timeline: &ReplicationTimeline,
    objects: &[NetObject],
    options: ReplicationJoinOptions,
) -> WbResult<()> {
    let refuse = |message: String, fix: &str| Err(TypedFailure::invalid_argument(message, fix));
    if !(1..=MAX_OBJECT_EVENTS).contains(&options.max_events) {
        return refuse(
            format!(
                "a limit of {} events is not between 1 and {MAX_OBJECT_EVENTS}",
                options.max_events
            ),
            "choose a limit in this range",
        );
    }
    if objects.len() > MAX_REPLICATION_OBJECTS {
        return refuse(
            format!(
                "there are {} objects, over {MAX_REPLICATION_OBJECTS}",
                objects.len()
            ),
            "join fewer objects at a time",
        );
    }
    let last = [
        timeline.events.last().map(|event| event.timestamp_us),
        timeline.partials.last().map(|partial| partial.timestamp_us),
        objects.iter().map(|object| object.observed_us).max(),
    ];
    if let Some(at) = last.into_iter().flatten().find(|&at| at > options.now_us) {
        return refuse(
            format!(
                "a packet or object is from {at} us, after the present {} us",
                options.now_us
            ),
            "give all times by the clock of the recording",
        );
    }
    let mut identities = HashSet::new();
    let mut addresses = HashMap::new();
    for given in objects {
        let NetIdentity { net_id, generation } = given.identity;
        if net_id == 0 || generation == 0 {
            return refuse(
                "the NetID or generation of an object is 0".into(),
                "give only objects that are replicated",
            );
        }
        if !identities.insert(given.identity) {
            return refuse(
                format!("two objects have the NetID {net_id} and generation {generation}"),
                "read the NetIDs of the live objects again",
            );
        }
        // A pooled object can have the same address in a later generation, but not another NetID.
        let address = given.object.address;
        if *addresses.entry(address).or_insert(net_id) != net_id {
            return refuse(
                format!("the object at 0x{:x} has two NetIDs", address.0),
                "read the NetIDs of the live objects again",
            );
        }
    }
    Ok(())
}
