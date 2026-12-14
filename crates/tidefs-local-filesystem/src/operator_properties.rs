// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Read-only operator projection of configured values and existing measurements.

use crate::{DatasetType, PoolDatasetOwner};
use serde_json::{json, Value};
use std::fmt::Write as _;
use tidefs_dataset_properties::{PropertyDefinitionV1, PropertySet, PropertySource, PropertyType, PropertyValue};
use tidefs_vfs_engine::{ByteUnits, LivePoolAdminResponse};

const POOL_CAPACITY: [&str; 4] = ["space.capacity", "space.used", "space.available", "objects.count"];
const FILESYSTEM_CAPACITY: [&str; 2] = ["space.used", "space.available"];
const FILESYSTEM_NAMESPACE: [&str; 7] = [
    "objects.inodes", "objects.directories", "objects.files", "objects.symlinks",
    "objects.snapshots", "state.next_inode", "state.generation",
];
const FILESYSTEM_LEDGER: [&str; 5] = [
    "space.logical_used", "space.accounted_physical", "space.reserved", "space.orphans", "space.snapshot_pinned",
];
const POOL_TOPOLOGY: [&str; 5] = [
    "state.health", "state.readonly", "members.expected", "members.present", "members.missing",
];
const POOL_IO: [&str; 4] = ["io.read_ops", "io.write_ops", "io.delete_ops", "objects.segments"];
const VOLUME_GEOMETRY: [&str; 2] = ["space.capacity", "layout.blocksize"];

pub fn known_pool_property(name: &str) -> bool {
    POOL_CAPACITY.contains(&name) || COMPRESSION_IO.contains(&name)
        || POOL_TOPOLOGY.contains(&name) || POOL_IO.contains(&name) || name == "state.generation"
        || tidefs_dataset_properties::build_pool_registry().iter().any(|def| def.name.as_str() == name)
}

pub fn known_dataset_property(name: &str) -> bool {
    matches!(name, "identity.guid" | "sync.guarantee")
        || FILESYSTEM_CAPACITY.contains(&name) || FILESYSTEM_NAMESPACE.contains(&name) || FILESYSTEM_LEDGER.contains(&name)
        || VOLUME_GEOMETRY.contains(&name)
        || tidefs_dataset_properties::build_registry().iter().any(|def| def.name.as_str() == name)
}

struct PropertyRow {
    name: String,
    ty: PropertyType,
    value: PropertyValue,
    source: String,
    readonly: bool,
}

impl PropertyRow {
    fn json(&self) -> Value {
        let value = match &self.value {
            PropertyValue::None => Value::Null,
            PropertyValue::U64(v) | PropertyValue::Size(v) => json!(v),
            PropertyValue::I64(v) => json!(v),
            PropertyValue::String(v) => json!(v),
            PropertyValue::Bool(v) => json!(v),
            PropertyValue::EnumVariant(v) => json!(v),
            PropertyValue::Bytes(v) => json!(v),
        };
        json!({
            "property": self.name, "value": value, "display_value": self.display(ByteUnits::Raw),
            "value_type": self.ty.label(), "source": self.source, "readonly": self.readonly,
        })
    }

    fn display(&self, units: ByteUnits) -> String {
        match self.value {
            PropertyValue::Size(n) => units.display(n).to_string(),
            PropertyValue::None if self.readonly => "-".to_string(),
            _ => self.value.to_string(),
        }
    }
}

#[derive(Default)]
pub struct PropertyRows(Vec<PropertyRow>);

impl PropertyRows {
    pub fn wants(selector: &str, name: &str) -> bool {
        selector == "all" || selector == name
    }

    pub fn configured(selector: &str, definitions: &[PropertyDefinitionV1], effective: &PropertySet) -> Self {
        Self(definitions.iter().filter(|def| Self::wants(selector, def.name.as_str())).map(|def| {
            let (value, source) = effective.get(&def.name).map_or_else(
                || (def.default_value.clone(), PropertySource::Default.to_string()),
                |entry| (entry.value.clone(), entry.source.to_string()),
            );
            PropertyRow { name: def.name.as_str().to_string(), ty: def.value_type, value, source, readonly: false }
        }).collect())
    }

    pub fn measured(&mut self, selector: &str, name: &str, ty: PropertyType, value: Option<PropertyValue>, source: &str) {
        if Self::wants(selector, name) {
            let (value, source) = match value {
                Some(value) => (value, source),
                None => (PropertyValue::None, "unavailable"),
            };
            self.0.push(PropertyRow { name: name.into(), ty, value, source: source.into(), readonly: true });
        }
    }

    pub fn list(mut self, operation: &str, family: Option<&str>, units: ByteUnits) -> LivePoolAdminResponse {
        if let Some(family) = family {
            let family = family.to_ascii_lowercase();
            let prefix = match family.as_str() {
                "performance" | "perf" => "perf",
                "access" | "compression" | "encryption" | "integrity" | "io" | "identity" |
                "layout" | "members" | "objects" | "snapshot" | "space" | "state" | "sync" => family.as_str(),
                _ => return LivePoolAdminResponse::error(1, format!("{operation}: unknown family '{family}'")),
            };
            self.0.retain(|row| row.name.split_once('.').is_some_and(|(family, _)| family == prefix));
        }
        if self.0.is_empty() {
            return LivePoolAdminResponse::ok_text("(no properties registered)");
        }
        LivePoolAdminResponse::ok_text(render_property_table(self.0, units))
    }

    pub fn render(self, pool: &str, object: &str, kind: &str, selector: &str, json: bool, units: ByteUnits) -> LivePoolAdminResponse {
        if json {
            return self.render_json(pool, object, kind, selector, None);
        }
        let mut rows = self.0;
        if selector == "all" {
            LivePoolAdminResponse::ok_text(render_property_table(rows, units))
        } else if let Some(row) = rows.pop() {
            let suffix = if row.readonly { "\naccess:    read-only" } else { "" };
            LivePoolAdminResponse::ok_text(format!("property:  {}\nvalue:     {}\nsource:    {}{suffix}", row.name, row.display(units), row.source))
        } else {
            LivePoolAdminResponse::error(1, format!("{kind} get: unknown property '{selector}'"))
        }
    }

    /// Render a live dataset report with identity from the open Pool.
    pub fn render_live_dataset(
        self, pool: &tidefs_local_object_store::pool::Pool, object: &str,
        kind: &str, selector: &str, json: bool, units: ByteUnits,
    ) -> LivePoolAdminResponse {
        let name = &pool.config().name;
        if json {
            self.render_json(name, object, kind, selector, Some(pool.pool_guid()))
        } else {
            self.render(name, object, kind, selector, false, units)
        }
    }

    pub fn render_pool(
        self, pool: &str, pool_uuid: [u8; 16], selector: &str, json: bool, units: ByteUnits,
    ) -> LivePoolAdminResponse {
        if json {
            self.render_json(pool, pool, "pool", selector, Some(pool_uuid))
        } else {
            self.render(pool, pool, "pool", selector, false, units)
        }
    }

    fn render_json(self, pool: &str, object: &str, kind: &str, selector: &str, pool_uuid: Option<[u8; 16]>) -> LivePoolAdminResponse {
        self.render_json_with_fields(pool, object, kind, selector, pool_uuid, [])
    }

    fn render_json_with_fields(
        mut self, pool: &str, object: &str, kind: &str, selector: &str, pool_uuid: Option<[u8; 16]>,
        extra: impl IntoIterator<Item = (String, Value)>,
    ) -> LivePoolAdminResponse {
        let mut value = if selector == "all" {
            self.0.sort_unstable_by(|a, b| a.name.cmp(&b.name));
            json!({"items": self.0.iter().map(PropertyRow::json).collect::<Vec<_>>()})
        } else if let Some(row) = self.0.pop() {
            row.json()
        } else {
            return LivePoolAdminResponse::error(1, format!("{kind} get: unknown property '{selector}'"));
        };
        let fields = value.as_object_mut().expect("property report is an object");
        fields.extend([
            ("ok".into(), json!(true)), ("operation".into(), json!("get")),
            ("pool".into(), json!(pool)), ("name".into(), json!(object)), ("type".into(), json!(kind)),
        ]);
        if let Some(pool_uuid) = pool_uuid {
            fields.insert("pool_name".into(), json!(pool));
            fields.insert("pool_uuid".into(), json!(crate::vfs_engine_impl::live_admin_hex_encode(&pool_uuid)));
        }
        fields.extend(extra);
        LivePoolAdminResponse::ok_machine_json(value.to_string())
    }
}

fn render_property_table(mut rows: Vec<PropertyRow>, units: ByteUnits) -> String {
    rows.sort_unstable_by(|a, b| a.name.cmp(&b.name));
    let width = rows.iter().map(|row| row.name.len()).max().unwrap_or(8).max(8);
    let displays: Vec<_> = rows.iter().map(|row| row.display(units)).collect();
    let value_width = displays.iter().map(|value| value.chars().count()).max().unwrap_or(5).max(5);
    let mut out = format!("{:<width$}  {:<value_width$}  {:<6}  {:<6}  SOURCE", "PROPERTY", "VALUE", "TYPE", "ACCESS");
    for (row, value) in rows.iter().zip(displays) {
        let access = if row.readonly { "ro" } else { "rw" };
        let ty = row.ty.label();
        let _ = write!(out, "\n{:<width$}  {value:<value_width$}  {ty:<6}  {access:<6}  {}", row.name, row.source);
    }
    out
}


impl PoolDatasetOwner {
    pub fn operator_dataset_properties(&mut self, path: &str, selector: &str, live: bool) -> Result<PropertyRows, String> {
        use PropertyType::Size;
        let source = if live { "live-owner" } else { "offline-root" };
        let (mut rows, id, kind) = dataset_metadata(self.pool_runtime(), path, selector, source)?;
        if kind == DatasetType::Filesystem {
            let names = FILESYSTEM_CAPACITY;
            if names.iter().any(|name| PropertyRows::wants(selector, name)) {
                // Offline attachment of the root is not a live mount, and another
                // mounted dataset's accounting must never leak into this row.
                let measured = (live && self.filesystem_is_attached(id))
                    .then(|| self.attached_dataset_capacity(id).ok()).flatten();
                rows.measured(selector, names[0], Size, measured.map(|(used, _)| PropertyValue::Size(used)), source);
                rows.measured(selector, names[1], Size, measured.map(|(_, available)| PropertyValue::Size(available)), source);
            }
            if FILESYSTEM_NAMESPACE.iter().any(|name| PropertyRows::wants(selector, name)) {
                let namespace = live.then(|| self.attached_namespace_stats(id)).flatten();
                let namespace = namespace.as_ref();
                let values = [
                    namespace.map(|v| v.inode_count as u64),
                    namespace.map(|v| v.directory_count as u64),
                    namespace.map(|v| v.file_count as u64),
                    namespace.map(|v| v.symlink_count as u64),
                    namespace.map(|v| v.snapshot_count as u64),
                    namespace.map(|v| v.next_inode_id),
                    namespace.map(|v| v.generation),
                ];
                for (name, value) in FILESYSTEM_NAMESPACE.into_iter().zip(values) {
                    rows.measured(selector, name, PropertyType::U64, value.map(PropertyValue::U64), source);
                }
            }
            if FILESYSTEM_LEDGER.iter().any(|name| PropertyRows::wants(selector, name)) {
                let counters = (live && self.filesystem_is_attached(id)).then(|| {
                    let previous = self.mounted_dataset_id();
                    self.select_attached_filesystem(*id.as_bytes());
                    let counters = self.space_counters();
                    self.select_attached_filesystem(previous);
                    counters
                });
                let values = [
                    counters.map(|v| v.logical_used_bytes), counters.map(|v| v.physical_used_bytes),
                    counters.map(|v| v.reserved_bytes), counters.map(|v| v.orphan_bytes),
                    counters.map(|v| v.pinned_snapshot_bytes),
                ];
                for (name, value) in FILESYSTEM_LEDGER.into_iter().zip(values) {
                    rows.measured(selector, name, Size, value.map(PropertyValue::Size), "dataset-accounting");
                }
            }
        }
        Ok(rows)
    }

    pub fn operator_pool_properties(&self, selector: &str, live: bool) -> PropertyRows {
        pool_properties(self.pool_runtime(), selector, live, self.dirty_file_reservations())
    }
}

fn dataset_metadata(
    runtime: &tidefs_pool_runtime::PoolRuntime,
    path: &str,
    selector: &str,
    source: &str,
) -> Result<(PropertyRows, crate::DatasetId, DatasetType), String> {
    let catalog = runtime.dataset_catalog();
    let id = catalog.lookup(path).map_err(|error| error.to_string())?;
    let kind = catalog.dataset_type(path).map_err(|error| error.to_string())?;
    let effective = catalog.get_properties_with_inheritance(path).map_err(|error| error.to_string())?;
    let mut rows = PropertyRows::configured(selector, &tidefs_dataset_properties::build_registry(), &effective);
    rows.measured(selector, "identity.guid", PropertyType::String, Some(PropertyValue::String(id.to_string())), source);
    rows.measured(selector, "sync.guarantee", PropertyType::String, catalog.sync_guarantee(path).ok().map(|s| PropertyValue::String(s.to_string())), source);
    if kind == DatasetType::Volume && VOLUME_GEOMETRY.iter().any(|name| PropertyRows::wants(selector, name)) {
        let geometry = runtime.open_volume(path).ok().map(|volume| volume.geometry());
        rows.measured(selector, VOLUME_GEOMETRY[0], PropertyType::Size, geometry.map(|v| PropertyValue::Size(v.capacity_bytes)), source);
        rows.measured(selector, VOLUME_GEOMETRY[1], PropertyType::Size, geometry.map(|v| PropertyValue::Size(v.block_size_bytes.into())), source);
    }
    Ok((rows, id, kind))
}

pub fn volume_properties(runtime: &tidefs_pool_runtime::PoolRuntime, path: &str, selector: &str, live: bool) -> Result<PropertyRows, String> {
    if runtime.dataset_catalog().dataset_type(path).map_err(|error| error.to_string())? != DatasetType::Volume {
        return Err(format!("'{path}' is not a volume"));
    }
    let source = if live { "live-owner" } else { "offline-root" };
    dataset_metadata(runtime, path, selector, source).map(|(rows, _, _)| rows)
}

/// Read Pool properties on the retained offline roster. Only a selected
/// volume-only catalog can supply properties without a filesystem key.
pub fn inspect_offline_pool_properties(
    pool: tidefs_local_object_store::pool::Pool,
    options: tidefs_local_object_store::StoreOptions,
    selector: &str,
    filesystem_key: impl FnOnce() -> Result<crate::RootAuthenticationKey, String>,
) -> Result<PropertyRows, String> {
    if !pool.is_read_only() || pool.is_locked() {
        return Err("Pool property inspection requires an unlocked read-only Pool".into());
    }
    let mut runtime = tidefs_pool_runtime::PoolRuntime::open(pool)
        .map_err(|error| format!("read-only Pool open failed: {error}"))?;
    let catalog = runtime.dataset_catalog().list_all();
    let has_filesystem = catalog.iter().any(|entry| entry.2 == DatasetType::Filesystem);
    if !has_filesystem && catalog.iter().any(|entry| entry.2 == DatasetType::Volume) {
        crate::require_no_raw_filesystem_root_slots(runtime.pool())
            .map_err(|error| error.to_string())?;
        return Ok(pool_properties(&runtime, selector, false, std::iter::empty()));
    }
    let key = filesystem_key()?;
    if has_filesystem && authenticate_named_only_filesystems(&mut runtime, key)?.is_some() {
        return Ok(pool_properties(&runtime, selector, false, std::iter::empty()));
    }
    PoolDatasetOwner::inspect_read_only_pool(runtime.into_pool(), options, key)
        .map(|fs| fs.operator_pool_properties(selector, false))
        .map_err(|error| format!("read-only filesystem open failed: {error}"))
}

/// Verify every named filesystem on an exported read-only Pool before using
/// one as the carrier for a Pool property operation. Return no carrier when
/// the default root exists or the catalog has no filesystems.
pub fn authenticate_named_only_filesystems(
    runtime: &mut tidefs_pool_runtime::PoolRuntime,
    key: crate::RootAuthenticationKey,
) -> Result<Option<String>, String> {
    if !runtime.pool().is_read_only() || runtime.pool().is_locked() {
        return Err("filesystem preflight requires an unlocked read-only Pool".into());
    }
    if runtime.dataset_catalog().contains("root") {
        return Ok(None);
    }
    let catalog = runtime.dataset_catalog().list_all();
    let filesystems = catalog.into_iter().filter(|entry| entry.2 == DatasetType::Filesystem);
    let mut carrier = None;
    for (path, id, _, _, _, state) in filesystems {
        if carrier.is_none() {
            crate::require_no_raw_filesystem_root_slots(runtime.pool())
                .map_err(|error| error.to_string())?;
        }
        if state.to_u8() != 0 {
            return Err(format!("filesystem '{path}' is not active"));
        }
        crate::recovery::recover_canonical_committed_state_for_dataset_admitting_pending_replicated_repair(
            runtime, id, key, crate::RecoveryPolicy::ReadOnly,
        )
        .map_err(|error| format!("read-only filesystem '{path}' open failed: {error}"))?;
        carrier.get_or_insert(path);
    }
    Ok(carrier)
}

pub fn pool_properties(
    runtime: &tidefs_pool_runtime::PoolRuntime,
    selector: &str,
    live: bool,
    dirty_filesystems: impl Iterator<Item = (crate::DatasetId, u64)>,
) -> PropertyRows {
    let mut rows = PropertyRows::configured(selector, &tidefs_dataset_properties::build_pool_registry(), runtime.pool_properties());
    let source = if live { "live-owner" } else { "offline-root" };
    let names = POOL_CAPACITY;
    if names.iter().any(|name| PropertyRows::wants(selector, name)) {
        let capacity = runtime.unreserved_capacity(dirty_filesystems).ok();
        rows.measured(selector, names[0], PropertyType::Size, capacity.map(|v| PropertyValue::Size(v.total_bytes)), source);
        rows.measured(selector, names[1], PropertyType::Size, capacity.map(|v| PropertyValue::Size(v.used_bytes)), source);
        rows.measured(selector, names[2], PropertyType::Size, capacity.map(|v| PropertyValue::Size(v.available_bytes)), source);
        rows.measured(selector, names[3], PropertyType::U64, capacity.map(|v| PropertyValue::U64(v.object_count)), source);
    }
    let pool = runtime.pool();
    rows.measured(selector, "state.generation", PropertyType::U64, Some(PropertyValue::U64(runtime.generation())), source);
    if POOL_TOPOLOGY.iter().any(|name| PropertyRows::wants(selector, name)) {
        let topology = pool.topology_status();
        for (name, ty, value) in [
            (POOL_TOPOLOGY[0], PropertyType::String, PropertyValue::String(format!("{:?}", topology.health))),
            (POOL_TOPOLOGY[1], PropertyType::Bool, PropertyValue::Bool(topology.read_only)),
            (POOL_TOPOLOGY[2], PropertyType::U64, PropertyValue::U64(topology.expected_members.into())),
            (POOL_TOPOLOGY[3], PropertyType::U64, PropertyValue::U64(topology.present_members.into())),
            (POOL_TOPOLOGY[4], PropertyType::U64, PropertyValue::U64(topology.missing_members.into())),
        ] {
            rows.measured(selector, name, ty, Some(value), source);
        }
    }
    if POOL_IO.iter().any(|name| PropertyRows::wants(selector, name)) {
        let stats = live.then(|| pool.stats());
        let stats = stats.as_ref();
        let values = [
            stats.map(|v| v.total_read_ops),
            stats.map(|v| v.total_write_ops),
            stats.map(|v| v.total_delete_ops),
            stats.map(|v| v.per_device.iter().map(|device| device.segment_count as u64).sum()),
        ];
        for (name, value) in POOL_IO.into_iter().zip(values) {
            rows.measured(selector, name, PropertyType::U64, value.map(PropertyValue::U64), "live-member");
        }
    }
    if COMPRESSION_IO.iter().any(|name| PropertyRows::wants(selector, name)) {
        let values = live.then(|| pool.compression_io_bytes()).flatten();
        add_compression(&mut rows, selector, values);
    }
    rows
}

pub fn device_report(
    runtime: &tidefs_pool_runtime::PoolRuntime,
    request: &tidefs_vfs_engine::LivePoolAdminRequest,
    selector: &str,
    property: &str,
) -> LivePoolAdminResponse {
    use PropertyType::{Bool, Size, String as Text, U64};
    let source = "live-member";
    let pool = runtime.pool();
    let topology = pool.topology_status();
    let guid = |id: &[u8; 16]| id.iter().map(|byte| format!("{byte:02x}")).collect::<String>();
    let mut matching = topology.members.iter().filter(|member| {
        guid(&member.device_guid).eq_ignore_ascii_case(selector)
            || member.runtime_locator.as_deref() == Some(std::path::Path::new(selector))
    });
    let Some(member) = matching.next() else {
        return LivePoolAdminResponse::error(1, format!("device get: no member matches '{selector}' in pool '{}'", request.pool));
    };
    if matching.next().is_some() {
        return LivePoolAdminResponse::error(1, format!("device get: '{selector}' matches multiple members; use a GUID"));
    }
    let member_guid = guid(&member.device_guid);
    let mut rows = PropertyRows::default();
    rows.measured(property, "identity.guid", Text, Some(PropertyValue::String(member_guid.clone())), source);
    rows.measured(property, "identity.index", U64, Some(PropertyValue::U64(member.device_index.into())), source);
    rows.measured(property, "identity.path", Text, member.runtime_locator.as_ref().map(|v| PropertyValue::String(v.display().to_string())), source);
    rows.measured(property, "state.present", Bool, Some(PropertyValue::Bool(member.present)), source);
    rows.measured(property, "state.health", Text, member.operational_state.map(|v| PropertyValue::String(format!("{v:?}"))), source);
    let measured = member.present.then(|| pool.member_observations(&member.device_guid)).flatten();
    let store = measured.as_ref().map(|v| &v.store);
    let status = measured.as_ref().map(|v| &v.status);
    for (name, ty, value) in [
        ("space.capacity", Size, measured.as_ref().map(|v| PropertyValue::Size(v.capacity_bytes))),
        ("space.used", Size, store.map(|v| PropertyValue::Size(v.live_bytes))),
        ("objects.count", U64, store.map(|v| PropertyValue::U64(v.live_objects as u64))),
        ("objects.segments", U64, store.map(|v| PropertyValue::U64(v.segment_count as u64))),
        ("io.read_ops", U64, store.map(|v| PropertyValue::U64(v.read_ops))),
        ("io.write_ops", U64, store.map(|v| PropertyValue::U64(v.write_ops))),
        ("io.delete_ops", U64, store.map(|v| PropertyValue::U64(v.delete_ops))),
        ("io.read_errors", U64, status.map(|v| PropertyValue::U64(v.read_errors))),
        ("io.write_errors", U64, status.map(|v| PropertyValue::U64(v.write_errors))),
        ("io.checksum_errors", U64, status.map(|v| PropertyValue::U64(v.checksum_errors))),
        ("io.mirror_read_retries", U64, store.map(|v| PropertyValue::U64(v.mirror_read_retry_count))),
    ] {
        rows.measured(property, name, ty, value, source);
    }
    add_compression(&mut rows, property, measured.and_then(|v| v.compression_io_bytes));
    let pool_name = &pool.config().name;
    if request.output.wants_json() {
        let member_path = member.runtime_locator.as_deref().and_then(std::path::Path::to_str);
        rows.render_json_with_fields(pool_name, &member_guid, "device", property, Some(pool.pool_guid()),
            [("member_path".into(), json!(member_path))])
    } else {
        rows.render(pool_name, &member_guid, "device", property, false, request.byte_units)
    }
}

const COMPRESSION_IO: [&str; 2] = ["compression.bytes_in", "compression.bytes_out"];

fn add_compression(rows: &mut PropertyRows, property: &str, values: Option<(u64, u64)>) {
    let source = "live-compression-writes";
    rows.measured(property, COMPRESSION_IO[0], PropertyType::Size, values.map(|(input, _)| PropertyValue::Size(input)), source);
    rows.measured(property, COMPRESSION_IO[1], PropertyType::Size, values.map(|(_, output)| PropertyValue::Size(output)), source);
}

pub fn snapshot_report(
    runtime: &tidefs_pool_runtime::PoolRuntime,
    request: &tidefs_vfs_engine::LivePoolAdminRequest,
    target: &str,
    property: &str,
) -> LivePoolAdminResponse {
    snapshot_properties(runtime, target, property, request.output.wants_json(), request.byte_units)
}

/// Render property rows for an already admitted, committed snapshot.
pub fn snapshot_properties(
    runtime: &tidefs_pool_runtime::PoolRuntime,
    target: &str,
    property: &str,
    json: bool,
    units: ByteUnits,
) -> LivePoolAdminResponse {
    use tidefs_pool_runtime::DatasetRootKind;
    use PropertyType::{Size, String as Text, U64};
    let pool = &runtime.pool().config().name;
    let rows = (|| -> Result<PropertyRows, String> {
        let (source_path, snapshot) = target.rsplit_once('@').ok_or_else(|| "expected a named snapshot".to_string())?;
        if source_path.is_empty() || source_path.contains('@') || snapshot.is_empty() || snapshot.contains('/') {
            return Err("expected one source and one snapshot".into());
        }
        let catalog = runtime.dataset_catalog();
        let source_type = catalog.dataset_type(source_path).map_err(|error| error.to_string())?;
        let (id, source_id, kind, source_generation, snapshot_generation, geometry) = match source_type {
            DatasetType::Filesystem => {
                let id = catalog.snapshot_lookup(target).map_err(|error| error.to_string())?;
                let source_id = catalog.lookup(source_path).map_err(|error| error.to_string())?;
                let root = runtime.load_snapshot_root(id).map_err(|error| error.to_string())?;
                if root.source_reference.dataset_id != source_id {
                    return Err("captured source does not match the catalog identity".into());
                }
                if root.source_reference.kind != DatasetRootKind::Filesystem {
                    return Err("captured source has the wrong dataset type".into());
                }
                runtime.load_root_reference(root.source_reference)
                    .map_err(|error| format!("could not verify the captured filesystem root: {error}"))?;
                (id, source_id, "filesystem", root.source_reference.semantic_generation, root.snapshot_generation, None)
            }
            DatasetType::Volume => {
                let summary = runtime.volume_snapshot_summary_at(target)
                    .map_err(|error| format!("could not verify the captured volume root: {error}"))?;
                (summary.snapshot_id, summary.source_dataset_id, "volume", summary.source_generation,
                    summary.snapshot_generation, Some(summary.geometry))
            }
            DatasetType::Snapshot => return Err("captured source has the wrong dataset type".into()),
        };
        let mut rows = PropertyRows::default();
        for (name, ty, value) in [
            ("identity.guid", Text, PropertyValue::String(id.to_string())),
            ("snapshot.source", Text, PropertyValue::String(tidefs_dataset_lifecycle::qualified_dataset_name(pool, source_path))),
            ("snapshot.source_guid", Text, PropertyValue::String(source_id.to_string())),
            ("snapshot.source_type", Text, PropertyValue::String(kind.to_string())),
            ("snapshot.source_generation", U64, PropertyValue::U64(source_generation)),
            ("state.generation", U64, PropertyValue::U64(snapshot_generation)),
        ] {
            rows.measured(property, name, ty, Some(value), "committed-snapshot");
        }
        if let Some(geometry) = geometry {
            rows.measured(property, VOLUME_GEOMETRY[0], Size, Some(PropertyValue::Size(geometry.capacity_bytes)), "committed-snapshot");
            rows.measured(property, VOLUME_GEOMETRY[1], Size, Some(PropertyValue::Size(geometry.block_size_bytes.into())), "committed-snapshot");
        }
        Ok(rows)
    })();
    match rows {
        Ok(rows) if json => rows.render_json(pool, target, "snapshot", property, Some(runtime.pool().pool_guid())),
        Ok(rows) => rows.render(pool, target, "snapshot", property, false, units),
        Err(error) => LivePoolAdminResponse::error(1, format!("snapshot get: '{target}': {error}")),
    }
}
