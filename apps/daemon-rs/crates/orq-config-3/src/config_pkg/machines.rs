//! Port of packages/config/src/machines.ts
//!
//! Machines: the owner's policy for every tailnet machine and paired bring-your-own machine.
//!
//! `machines.json`: one record per machine id (`ts:<StableID>` or `box:<boxId>`) with its visibility, capabilities, SSH overrides, the
//! paired box and Wake-on-LAN details. Discovered facts (hostname, OS, online) are never stored here: they come live from Tailscale.
//! Records are read field by field, so one unreadable field neither opens a machine nor drops the rest of its record; what this build
//! cannot read is kept verbatim, and unknown keys survive a rewrite. Enum-like fields are plain strings so a newer build's values are not
//! dropped; `resolve_machine_policy` narrows them.
use orq_config_1::config_pkg::records::{other_version, without_keys};
use super::sessions::readable_entries;
use indexmap::IndexMap;
use rt::json::{self, Value};
use rt::{Error, string_enum};
use serde::{Deserialize, Serialize};
use serde_json::json;
use zod::{PathSegment, z};

type Map = json::Map<String, Value>;

pub const MACHINES_STORE_VERSION: i64 = 1;

// Policy

string_enum! {
    /// Who may use a machine. `Hidden`: only the owner sees it, in Settings, and Orquester never connects to it; `Ask`: visible to agents,
    /// every use goes through an approval card; `Free`: visible to agents and used without a card.
    pub enum MachineVisibility {
        Hidden = "hidden",
        Ask = "ask",
        Free = "free",
    }
}
pub const MACHINE_VISIBILITIES: &[MachineVisibility] = MachineVisibility::ALL;

/// Whether `value` names a visibility this build knows (`MachineVisibility::from_name` gives it).
pub fn is_machine_visibility(value: &str) -> bool {
    MachineVisibility::from_name(value).is_some()
}

/// What a visible machine may be used for; a capability that is off behaves like `Hidden` for that purpose.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MachineCapabilities {
    /// Device simulators.
    pub devices: bool,
    /// Commands and SSH (`ssh orq-<name>`, box exec).
    pub commands: bool,
    /// Agent chats and projects placed on it.
    pub chats: bool,
}
impl MachineCapabilities {
    /// `capabilities[capability]`.
    pub const fn get(&self, capability: MachineCapability) -> bool {
        match capability {
            MachineCapability::Devices => self.devices,
            MachineCapability::Commands => self.commands,
            MachineCapability::Chats => self.chats,
        }
    }
    /// `capabilities[capability] = on`.
    pub fn set(&mut self, capability: MachineCapability, on: bool) {
        match capability {
            MachineCapability::Devices => self.devices = on,
            MachineCapability::Commands => self.commands = on,
            MachineCapability::Chats => self.chats = on,
        }
    }
}

string_enum! {
    /// `keyof MachineCapabilities`.
    pub enum MachineCapability {
        Devices = "devices",
        Commands = "commands",
        Chats = "chats",
    }
}
pub const MACHINE_CAPABILITIES: &[MachineCapability] = MachineCapability::ALL;

/// A machine's effective visibility and capabilities.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachinePolicy {
    pub visibility: MachineVisibility,
    pub capabilities: MachineCapabilities,
}

/// Every newly discovered tailnet peer: hidden, with every capability off.
pub const NEW_TAILNET_PEER_POLICY: MachinePolicy =
    MachinePolicy { visibility: MachineVisibility::Hidden, capabilities: MachineCapabilities { devices: false, commands: false, chats: false } };

/// What the policy rules read of a paired bring-your-own machine's box record (`{ deviceHost?: boolean }`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct ByoMachineBox {
    pub device_host: Option<bool>,
}

/// The migration rule for a bring-your-own machine paired before machine policies existed: `Ask`, with `devices` carried over from its box
/// record's `deviceHost` flag and commands and chats on, so nothing changes until the owner chooses.
pub fn migrated_byo_machine_policy(r#box: ByoMachineBox) -> MachinePolicy {
    MachinePolicy {
        visibility: MachineVisibility::Ask,
        capabilities: MachineCapabilities { devices: r#box.device_host == Some(true), commands: true, chats: true },
    }
}

/// The policy a machine runs under, the single resolution point:
/// - a stored record with a known `visibility` wins; a capability it lacks (or holds as a non-boolean) reads as off;
/// - a stored `visibility` this build does not know reads as `Hidden` with everything off: never more open than the owner chose;
/// - no record: a paired box (`byo` given) gets `migrated_byo_machine_policy`; anything else `NEW_TAILNET_PEER_POLICY`.
pub fn resolve_machine_policy(stored: Option<&StoredMachine>, byo: Option<ByoMachineBox>) -> MachinePolicy {
    let Some((stored, visibility)) = stored.and_then(|stored| Some((stored, stored.visibility.as_deref()?))) else {
        return byo.map_or(NEW_TAILNET_PEER_POLICY, migrated_byo_machine_policy);
    };
    let Some(visibility) = MachineVisibility::from_name(visibility) else {
        return NEW_TAILNET_PEER_POLICY;
    };
    let on = |flag: fn(&StoredMachineCapabilities) -> Option<bool>| stored.capabilities.as_ref().and_then(flag) == Some(true);
    MachinePolicy { visibility, capabilities: MachineCapabilities { devices: on(|c| c.devices), commands: on(|c| c.commands), chats: on(|c| c.chats) } }
}

// Records

zod::schema! {
    pub static STORED_MACHINE_SSH_SCHEMA = z::object([
        ("user", z::string().min(1).optional()),
        ("port", z::number().int().min(1).max(65535).optional()),
        ("identityFile", z::string().min(1).optional()),
        ("alias", z::string().min(1).optional()),
    ])
    .passthrough();

    pub static STORED_WOL_NIC_SCHEMA = z::object([
        ("name", z::string().optional()),
        ("mac", z::string().min(1)),
        ("ipv4", z::string().nullable().default(Value::Null)),
        ("prefixLength", z::number().int().min(0).max(32).nullable().default(Value::Null)),
        ("broadcast", z::string().nullable().default(Value::Null)),
        ("wolEnabled", z::boolean().nullable().default(Value::Null)),
    ])
    .passthrough();

    /// `nics` is read entry by entry (an unreadable NIC is dropped).
    pub static STORED_MACHINE_WOL_SCHEMA = z::object([
        ("nics", readable_entries(STORED_WOL_NIC_SCHEMA.clone()).default(json!([]))),
        ("updatedAt", z::string()),
    ])
    .passthrough();

    pub static STORED_MACHINE_SCHEMA = z::object([
        ("visibility", z::string().optional()),
        (
            "capabilities",
            z::object([("devices", z::boolean().optional()), ("commands", z::boolean().optional()), ("chats", z::boolean().optional())])
                .passthrough()
                .optional(),
        ),
        ("ssh", STORED_MACHINE_SSH_SCHEMA.optional()),
        ("byoBoxId", z::string().min(1).optional()),
        ("wol", STORED_MACHINE_WOL_SCHEMA.optional()),
        ("updatedAt", z::string().optional()),
    ])
    .passthrough();
}

/// Per-machine SSH overrides for "Pair over SSH". Absent fields use the host's SSH setup (`~/.ssh/config`, default key
/// `~/.ssh/id_ed25519`).
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct StoredMachineSsh {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub port: Option<i64>,
    /// Absolute path of the private key on the daemon's machine (never its contents).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub identity_file: Option<String>,
    /// An existing `~/.ssh/config` host to connect through instead of the machine's tailnet name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub alias: Option<String>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
    #[serde(skip)]
    pub key_order: rt::KeyOrder,
}
rt::keys_as_set!(StoredMachineSsh: ["user", "port", "identityFile", "alias"]);

/// One wired NIC as `orq-agent` last reported it (box protocol `BoxNic`), for Wake-on-LAN.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredWolNic {
    /// Interface name on the machine (`enp5s0`, `Ethernet`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// `aa:bb:cc:dd:ee:ff`, lowercase.
    pub mac: String,
    pub ipv4: Option<String>,
    #[serde(default, with = "rt::serde_ext::int_opt")]
    pub prefix_length: Option<i64>,
    pub broadcast: Option<String>,
    /// Wake-on-magic-packet is enabled on the NIC; `None` when the OS would not say.
    pub wol_enabled: Option<bool>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// The Wake-on-LAN details of a machine.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredMachineWol {
    pub nics: Vec<StoredWolNic>,
    /// ISO time of the report these came from.
    pub updated_at: String,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// `StoredMachine["capabilities"]`: optional fields, so a partial record still parses.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredMachineCapabilities {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub devices: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commands: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chats: Option<bool>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// One machine's record, keyed by machine id in `MachinesFile::machines`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct StoredMachine {
    /// A plain string: read it through `resolve_machine_policy`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub visibility: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<StoredMachineCapabilities>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ssh: Option<StoredMachineSsh>,
    /// The paired bring-your-own box record (`boxes.json`) this machine is, when paired.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub byo_box_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wol: Option<StoredMachineWol>,
    /// ISO time the owner last changed this record.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
    /// In memory only: the fields `parse_machines_file` could not read, as found. Written back unless the record has the field again; it
    /// travels with the record when that moves to another id.
    #[serde(skip)]
    pub unreadable: Map,
    #[serde(skip)]
    pub key_order: rt::KeyOrder,
}
rt::keys_as_set!(StoredMachine: ["visibility", "capabilities", "ssh", "byoBoxId", "wol", "updatedAt"]);

/// A read `machines.json`, with everything this build cannot use kept verbatim. Not serialised as is: `serialize_machines_file`.
#[derive(Clone, Debug, PartialEq)]
pub struct MachinesFile {
    /// Always `MACHINES_STORE_VERSION`.
    pub version: i64,
    /// Machine id → readable record.
    pub machines: IndexMap<String, StoredMachine>,
    /// Machine id → an entry that is no record at all, as found (written back unchanged).
    pub rejected: Map,
    /// Every top-level key but `version` and `machines`, as found.
    pub extra: Map,
}

/// No machines.
pub fn create_default_machines_file() -> MachinesFile {
    MachinesFile { version: MACHINES_STORE_VERSION, machines: IndexMap::new(), rejected: Map::new(), extra: Map::new() }
}

/// The parts of a record whose own fields are read one by one.
const FIELD_GROUPS: [&str; 2] = ["capabilities", "ssh"];

/// One record without the fields this build cannot read (they go to `unreadable`); `None` when the entry is no object. An unreadable
/// `visibility` reads as `hidden`, and the box id of an unreadable link is taken from a `box:<boxId>` machine id: the machine is never more
/// open than its owner chose.
fn read_machine(id: &str, entry: &Value) -> Option<StoredMachine> {
    let mut readable = entry.as_object()?.clone();
    let mut unreadable = Map::new();
    let set_aside = |from: &mut Map, to: &mut Map, field: &str| {
        if let Some(value) = json::delete(from, field) {
            to.insert(field.to_owned(), value);
        }
    };
    let issues = STORED_MACHINE_SCHEMA.safe_parse(entry).err().map(|error| error.issues).unwrap_or_default();
    for issue in &issues {
        let Some(field) = issue.path.first().and_then(PathSegment::as_key) else { continue };
        match issue.path.get(1).and_then(PathSegment::as_key) {
            Some(key) if FIELD_GROUPS.contains(&field) => {
                let aside = unreadable.entry(field).or_insert_with(|| json!({}));
                if let (Some(group), Some(aside)) = (readable.get_mut(field).and_then(Value::as_object_mut), aside.as_object_mut()) {
                    set_aside(group, aside, key);
                }
            }
            _ => set_aside(&mut readable, &mut unreadable, field),
        }
    }
    if unreadable.contains_key("visibility") {
        readable.insert("visibility".into(), MachineVisibility::Hidden.as_str().into());
    }
    if let Some(box_id) = id.strip_prefix("box:").filter(|_| unreadable.contains_key("byoBoxId")) {
        readable.insert("byoBoxId".into(), box_id.into());
    }
    let machine = STORED_MACHINE_SCHEMA.safe_parse_as::<StoredMachine>(&Value::Object(readable)).ok()?;
    Some(StoredMachine { unreadable, ..machine })
}

/// The record as written: its unreadable fields put back where it has none of its own (`hidden` may stand for an unreadable `visibility`).
fn written_machine(machine: &StoredMachine) -> Value {
    let mut out = json::to_value(machine);
    for (field, value) in &machine.unreadable {
        match out.get_mut(field) {
            None => out[field] = value.clone(),
            Some(Value::Object(current)) if FIELD_GROUPS.contains(&field.as_str()) => {
                for (key, value) in value.as_object().into_iter().flatten() {
                    current.entry(key).or_insert_with(|| value.clone());
                }
            }
            Some(current) if field == "visibility" && current == MachineVisibility::Hidden.as_str() => *current = value.clone(),
            Some(_) => {}
        }
    }
    out
}

/// Tolerant read, record by record and field by field. The OUTER shape is an error (not an object, `machines` not an object, a `version`
/// other than 1): the daemon then moves the file aside.
pub fn parse_machines_file(raw: &Value) -> rt::Result<MachinesFile> {
    let Some(record) = raw.as_object() else {
        return Err(Error::new("Not a machines file (the file is not a JSON object)"));
    };
    if let Some(version) = other_version(record, MACHINES_STORE_VERSION) {
        return Err(Error::new(format!("Not a version-{MACHINES_STORE_VERSION} machines file (version {version})")));
    }
    let entries = record.get("machines");
    if entries.is_some_and(|machines| !machines.is_object()) {
        return Err(Error::new("Not a machines file (machines: expected an object)"));
    }
    let mut machines = IndexMap::new();
    let mut rejected = Map::new();
    // `__proto__` never becomes an own key of the plain object TS fills.
    for (id, entry) in entries.and_then(Value::as_object).into_iter().flatten().filter(|(id, _)| *id != "__proto__") {
        match read_machine(id, entry) {
            Some(machine) if !id.is_empty() => {
                machines.insert(id.clone(), machine);
            }
            _ => {
                rejected.insert(id.clone(), entry.clone());
            }
        }
    }
    Ok(MachinesFile { version: MACHINES_STORE_VERSION, machines, rejected, extra: without_keys(record, &["version", "machines"]) })
}

/// The on-disk JSON. A readable record replaces an unreadable one under the same id.
pub fn serialize_machines_file(file: &MachinesFile) -> Map {
    let mut machines = file.rejected.clone();
    machines.extend(file.machines.iter().map(|(id, machine)| (id.clone(), written_machine(machine))));
    json::order_keys(&mut machines);
    let mut out = file.extra.clone();
    out.insert("version".into(), MACHINES_STORE_VERSION.into());
    out.insert("machines".into(), machines.into());
    out
}

#[cfg(test)]
#[path = "machines_test.rs"]
mod machines_test;
