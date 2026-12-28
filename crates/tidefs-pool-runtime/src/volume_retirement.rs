// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note

use super::*;
use tidefs_local_object_store::pool::RawNamedHistoryPressure;

// Bound a single scan independently of inode count or media capacity. Exhaustion
// leaves canonical nomination history intact and permits independent file work.
pub(super) const MAX_ROOT_BIRTHS: usize = 1024;
const MAX_GRAPH_KEYS: usize = 32_768;
// Exclusive open or offline rollback can afford a longer complete scan. Keep
// the same graph budget and never spend a partial nomination history.
const MAX_EXCLUSIVE_ROOT_BIRTHS: usize = 4096;
pub(super) const MAX_EXPORTED_NAMED_ROOT_BIRTHS: usize = 16_384;
// The mounted owner must return to foreground work. A larger inventory
// remains on its durable cursor for the existing administrative/reopen path.
pub(super) const MOUNTED_RELEASE_SCAN_LIMIT: usize = 1024;

pub(super) struct ReleaseProtection {
    selected: BTreeSet<ObjectKey>,
    held: BTreeSet<ObjectKey>,
    removable_plans: BTreeSet<ObjectKey>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ReleaseScope {
    Online,
    WritableReopen,
}

pub(super) fn administrative_release_protection(
    runtime: &PoolRuntime, scope: ReleaseScope,
) -> Result<Option<ReleaseProtection>> {
    let mounted = release_protection(runtime, MOUNTED_RELEASE_SCAN_LIMIT)?;
    // Writable import can afford one larger bounded scan before handing
    // the singleton to foreground work. Reuse its funded cursor path even
    // without a grant; supported mirror recovery keeps its grant-only rule.
    if mounted.is_some() || scope != ReleaseScope::WritableReopen
        || !(runtime.pool.has_single_raw_checkpoint_inventory()
            || runtime.pool.has_complete_raw_retirement_erasure()
            || runtime.root.file_reservations.total != 0)
    {
        return Ok(mounted);
    }
    release_protection(runtime, MAX_GRAPH_KEYS)
}

fn release_protection(runtime: &PoolRuntime, key_limit: usize) -> Result<Option<ReleaseProtection>> {
    let pins = runtime.volume_read_pins.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if runtime.root.dataset_roots.len().saturating_add(pins.roots.len()) > key_limit {
        return Ok(None);
    }
    let roots = pins.roots.values().copied().collect::<Vec<_>>();
    drop(pins);
    let scan = || -> RetirementScanResult<_> {
        let mut protected = DatasetRetirementGraph::new(key_limit);
        protected.add_roots(&runtime.pool, &runtime.root, false)?;
        protected.nominate(canonical_pool_root_key())?;
        let mut removable_plans = BTreeSet::new();
        for cursor in runtime.root.volume_reclaim_cursors.iter() {
            // The same scan can support successive cursor publications.
            // Root/reader protection stays fixed, but a cursor can finish
            // between turns. Check completion at the point of retirement.
            if !protected.keys.contains(&cursor.plan.object_key) {
                removable_plans.insert(cursor.plan.object_key);
            }
            protected.nominate(cursor.plan.object_key)?;
        }
        let mut held = DatasetRetirementGraph::new(key_limit);
        for root in roots {
            if !protected.volume_roots.contains(&root.object_key) {
                held.add_volume(&runtime.pool, root, false)?;
            }
        }
        protected.verify_pack_ranges(&runtime.pool)?;
        held.verify_pack_ranges(&runtime.pool)?;
        removable_plans.retain(|key| !held.keys.contains(key));
        Ok(ReleaseProtection { selected: protected.keys, held: held.keys, removable_plans })
    };
    match scan() {
        Ok(protection) => Ok(Some(protection)),
        Err(VolumeRetirementScanError::Deferred) => Ok(None),
        Err(VolumeRetirementScanError::Untrusted(error)) => Err(error),
    }
}

pub(super) fn resume_bounded_release(runtime: &mut PoolRuntime, limit: usize) -> Result<usize> {
    if limit == 0 || !runtime.has_mounted_volume_reclaim_work() {
        return Ok(0);
    }
    let Some(protection) = release_protection(runtime, MOUNTED_RELEASE_SCAN_LIMIT)? else {
        return Ok(0);
    };
    resume_protected_release(runtime, limit, &protection)
}

/// The exclusive owner retains the same selected semantic roots across these
/// cursor-only publications. Keeping formerly selected plan keys in the
/// protection is conservative. A retired pin cannot add a new live root.
pub(super) fn resume_protected_release(
    runtime: &mut PoolRuntime, limit: usize, protection: &ReleaseProtection,
) -> Result<usize> {
    if !runtime.has_mounted_volume_reclaim_work() { return Ok(0); }
    let floor = runtime.held_administrative_payload_bytes()?;
    select_release_step(runtime, limit, protection, floor, CursorCut::Quiet(std::marker::PhantomData))
}

#[cfg(target_os = "linux")]
pub(super) fn resume_private_release(runtime: &mut PoolRuntime, turn: &tidefs_local_object_store::pool::transactions::CheckpointTurn,
    limit: usize, floor: u64) -> Result<usize> {
    if limit == 0 { return Ok(0); }
    let Some(protection) = release_protection(runtime, MOUNTED_RELEASE_SCAN_LIMIT)? else { return Ok(0); };
    select_release_step(runtime, limit, &protection, floor, CursorCut::Private(turn))
}

enum CursorCut<'a> {
    Quiet(std::marker::PhantomData<&'a ()>),
    #[cfg(target_os = "linux")]
    Private(&'a tidefs_local_object_store::pool::transactions::CheckpointTurn),
}

fn select_release_step(runtime: &mut PoolRuntime, limit: usize, protection: &ReleaseProtection,
    credit: u64, cut: CursorCut<'_>) -> Result<usize> {
    let limit = limit.min(16);
    if limit == 0 { return Ok(0); }
    // The selected root bounds the cursor list. Charge each full plan read,
    // even if its first key parks. Finish at most one publication per turn.
    let mut budget = MOUNTED_RELEASE_SCAN_LIMIT as u64;
    for (index, cursor) in runtime.root.volume_reclaim_cursors.iter().copied().enumerate() {
        let complete = cursor.next_index == cursor.candidate_count;
        if complete && !protection.removable_plans.contains(&cursor.plan.object_key) {
            continue;
        }
        let mut keys = Vec::new();
        let mut release_plan = None;
        let advanced = if complete {
            // A completed cursor no longer depends on the plan body. Both its
            // deletion and the subsequent cursor removal are replayable.
            keys.push(cursor.plan.object_key);
            1
        } else {
            let Some(left) = budget.checked_sub(cursor.candidate_count) else {
                continue;
            };
            budget = left;
            let plan = load_volume_reclaim_plan(&runtime.pool, cursor.plan)?;
            if plan.len() as u64 != cursor.candidate_count {
                return Err(PoolRuntimeError::CorruptRoot("volume-reclaim plan count differs from its cursor"));
            }
            let mut advanced = 0;
            for &key in plan.iter().skip(cursor.next_index as usize).take(limit) {
                if !protection.selected.contains(&key) {
                    if protection.held.contains(&key) {
                        break;
                    }
                    keys.push(key);
                }
                advanced += 1;
            }
            if advanced == 0 {
                continue;
            }
            release_plan = Some(plan);
            advanced
        };
        let mut next = runtime.root.clone();
        if complete {
            std::sync::Arc::make_mut(&mut next.volume_reclaim_cursors).remove(index);
        } else {
            std::sync::Arc::make_mut(&mut next.volume_reclaim_cursors)[index].next_index += advanced as u64;
        }
        next.generation = next_generation(next.generation)?;
        runtime.validate_root_publication(&next)?;
        next.member_next_records = runtime.pool.raw_member_next_records();
        let root_len = next.encoded_len();
        let checkpoint_floor = runtime.protect_root_growth(credit, root_len)?;
        let plan_matches = |bytes: &[u8]| !complete || blake3::hash(bytes).as_bytes() == &cursor.plan.digest;
        #[cfg(target_os = "linux")]
        let _read_exclusion = if let CursorCut::Private(turn) = &cut {
            let Some(exclusion) = runtime.pool.hold_private_cursor_reads(turn)? else { return Ok(0); };
            if !runtime.pool.try_retire_private_cursor(&exclusion, &keys, plan_matches, root_len, checkpoint_floor)? {
                return Ok(0);
            }
            if turn.publication_host().is_none() {
                if keys.is_empty() { return Ok(0); }
                runtime.publication_requires_reopen = true;
                return Err(PoolRuntimeError::PublicationRequiresReopen);
            }
            Some(exclusion)
        } else { None };
        if matches!(cut, CursorCut::Quiet(_)) && !keys.is_empty()
            && !runtime.pool.try_retire_before_checkpoint(&keys, plan_matches, &[], root_len, checkpoint_floor)?
        {
            if runtime.pool.has_complete_raw_retirement_erasure() {
                // A read-only fit refusal is not permission for a serial
                // deletion or independent inventory transition on this roster.
                return Ok(0);
            }
            let candidates: Vec<_> = if let Some(plan) = release_plan {
                plan.into_iter().skip(cursor.next_index as usize)
                    .take_while(|key| protection.selected.contains(key) || !protection.held.contains(key))
                    .filter(|key| !protection.selected.contains(key)).collect()
            } else {
                // The selected cursor is complete. Its plan is no longer a
                // dependency; an interrupted removal can retry from absence.
                keys.clone()
            };
            let expected = runtime.selected_canonical_predecessor_digest()?;
            let demand = checkpoint_floor.checked_add(runtime.pool.data_object_append_cost(root_len as u64)?)
                .ok_or(StoreError::NoSpace)?;
            if !runtime.pool.checkpoint_released_volume_pairs(&candidates, expected, demand, plan_matches)?
                || !runtime.pool.try_retire_before_checkpoint(&keys, plan_matches, &[], root_len, checkpoint_floor)?
            {
                return Ok(0);
            }
        }
        if let Err(error) = runtime.publish_root_with_required_dependencies(next, &[], Some(credit)) {
            if keys.is_empty() && matches!(error, PoolRuntimeError::Store(StoreError::NoSpace)) {
                return Ok(0);
            }
            if !keys.is_empty() {
                runtime.publication_requires_reopen = true;
            }
            return Err(error);
        }
        runtime.last_volume_reclaim = VolumeReclaimOutcome {
            candidate_objects: if complete { 0 } else { advanced as u64 },
            handed_off_objects: if complete { 0 } else { keys.len() as u64 },
            pending_objects: runtime.pending_volume_reclaim_objects(),
            pending_plans: runtime.root.volume_reclaim_cursors.len() as u64,
            handoff_error: None,
        };
        return Ok(advanced);
    }
    Ok(0)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum CheckpointCaller {
    Mounted { before_volume_write: bool },
    Standalone,
    IdleNamedVolume,
    OfflineRollback,
}

pub(super) fn checkpoint(
    runtime: &mut PoolRuntime,
    latest: Option<ObjectKey>,
    files: &[ObjectKey],
    permits_file_payload: impl FnMut(ObjectKey, &[u8]) -> bool,
    caller: CheckpointCaller,
) -> Result<(u64, Vec<ObjectKey>)> {
    if runtime.external_mutation_deadline.is_some() || runtime.root.replicated_volume.is_some() {
        return Ok((0, Vec::new()));
    }
    runtime.ensure_publishable()?;
    if runtime.pending_metadata.is_some() {
        return Ok((0, Vec::new()));
    }
    let early_singleton = matches!(caller, CheckpointCaller::Mounted { before_volume_write: true })
        && runtime.mounted_singleton_named_history_due();
    let ordinary_due = match caller {
        CheckpointCaller::Mounted { .. } => early_singleton || runtime.has_mounted_raw_checkpoint_work(),
        CheckpointCaller::Standalone => runtime.pool.has_raw_online_checkpoint_work()
            || runtime.pool.has_raw_birth_checkpoint_work(MAX_ROOT_BIRTHS),
        CheckpointCaller::IdleNamedVolume => runtime.has_idle_named_volume_retirement_work(),
        CheckpointCaller::OfflineRollback => runtime.pool.has_raw_online_checkpoint_work(),
    };
    if !ordinary_due && (files.is_empty() || !runtime.pool.has_raw_checkpoint_work_for_files()) {
        return Ok((0, Vec::new()));
    }
    if runtime.raw_mirror_checkpoint_waits_for_payload_claims() {
        return Ok((0, Vec::new()));
    }
    let named_mirror = runtime.pool.has_complete_raw_protection_mirror();
    if !runtime.pool.has_single_raw_checkpoint_inventory() && !named_mirror {
        return runtime.pool.checkpoint_one_raw_member_online_with_retirement(latest, files, permits_file_payload).map_err(Into::into);
    }
    if runtime.root.generation == 0 { return Ok((0, Vec::new())); }
    // Named history gets one semantic scan at a frontier; later bounded
    // file batches can advance without consuming the named nominations.
    if !ordinary_due {
        let expected = runtime.selected_canonical_predecessor_digest()?;
        return runtime.pool.checkpoint_raw_preserving_named_history(expected, latest, files, permits_file_payload).map_err(Into::into);
    }
    let root_birth_limit = if caller == CheckpointCaller::OfflineRollback {
        MAX_EXCLUSIVE_ROOT_BIRTHS
    } else {
        MAX_ROOT_BIRTHS
    };
    let mut permits_file_payload = permits_file_payload;
    match select(
        runtime,
        matches!(caller, CheckpointCaller::Mounted { .. }),
        match caller {
            CheckpointCaller::Mounted { .. } if !early_singleton => RawNamedHistoryPressure::MountedMirror,
            CheckpointCaller::Mounted { .. } | CheckpointCaller::Standalone => RawNamedHistoryPressure::CompleteRoster,
            CheckpointCaller::IdleNamedVolume => RawNamedHistoryPressure::SingletonIdleNamedVolume,
            CheckpointCaller::OfflineRollback => RawNamedHistoryPressure::Bytes,
        },
        root_birth_limit,
        None,
        latest,
        files,
        &mut permits_file_payload,
    ) {
        Ok(Some(report)) => Ok(report),
        Ok(None) | Err(VolumeRetirementScanError::Deferred) if named_mirror => Ok((0, Vec::new())),
        Ok(None) | Err(VolumeRetirementScanError::Deferred) => {
            let expected = runtime.selected_canonical_predecessor_digest()?;
            runtime.pool.checkpoint_raw_preserving_named_history(expected, latest, files, permits_file_payload).map_err(Into::into)
        }
        Err(VolumeRetirementScanError::Untrusted(error)) => Err(error),
    }
}

/// Recover bounded history that crossed the ordinary mounted scan limit.
pub(super) fn retire_exported_named_history_overflow(runtime: &mut PoolRuntime) -> Result<()> {
    let pressure = if runtime.pool.has_complete_raw_protection_mirror() {
        RawNamedHistoryPressure::ExportedMirrorOverflow { mounted_limit: MAX_ROOT_BIRTHS }
    } else {
        RawNamedHistoryPressure::SingletonIdleNamedVolume
    };
    match select(
        runtime,
        false,
        pressure,
        MAX_EXPORTED_NAMED_ROOT_BIRTHS,
        None,
        None,
        &[],
        &mut |_, _| false,
    ) {
        Ok(_) | Err(VolumeRetirementScanError::Deferred) => Ok(()),
        Err(VolumeRetirementScanError::Untrusted(error)) => Err(error),
    }
}

/// Retire a bounded history during exclusive writable open. A fragmented
/// inventory can strand released bytes even with few root births. Only
/// after its retirement settles may a small repack use the freed ranges.
pub(super) fn retire_named_on_writable_reopen(runtime: &mut PoolRuntime) -> Result<()> {
    if runtime.pool.has_complete_raw_protection_mirror() {
        let file_floor = runtime.volume_write_file_floor()?;
        let root = runtime.selected_canonical_predecessor_digest()?;
        if runtime.pool.resume_raw_mirror_reopen_tail(root, file_floor)? {
            return Ok(());
        }
        if runtime.pool.has_fragmented_raw_mirror_inventory() {
            match select(runtime, false, RawNamedHistoryPressure::FundedMirrorReopen { file_floor },
                MAX_EXCLUSIVE_ROOT_BIRTHS, None, None, &[], &mut |_, _| false,
            ) {
                Ok(_) | Err(VolumeRetirementScanError::Deferred) => {},
                Err(VolumeRetirementScanError::Untrusted(error)) => return Err(error),
            }
        }
        return Ok(());
    }
    let fragmented = runtime.pool.has_fragmented_raw_idle_window();
    let overflow = runtime.pool.raw_singleton_has_named_history_overflow(MAX_ROOT_BIRTHS, MAX_EXCLUSIVE_ROOT_BIRTHS);
    if !(fragmented || overflow) {
        return Ok(());
    }
    match select(runtime, false, RawNamedHistoryPressure::SingletonIdleNamedVolume,
        MAX_EXCLUSIVE_ROOT_BIRTHS, None, None, &[], &mut |_, _| false,
    ) {
        Ok(_) | Err(VolumeRetirementScanError::Deferred) => {},
        Err(VolumeRetirementScanError::Untrusted(error)) => return Err(error),
    }
    if runtime.pool.raw_idle_consolidation_due(RawRepack::Idle) {
        let floor = runtime.volume_write_file_floor()?;
        if runtime.pool.raw_data_append_credit()?.is_some_and(|credit| credit >= floor) {
            let expected = runtime.selected_canonical_predecessor_digest()?;
            runtime.pool.consolidate_idle_raw_window(expected, RawRepack::Idle)?;
        }
    }
    Ok(())
}

/// Spend named nomination history only after the same complete semantic
/// scan as the idle worker. This ingress has no file retirement authority
/// and a detached pin parks the attempt.
pub(super) fn funded_named_turn(runtime: &mut PoolRuntime, file_floor: u64) -> Result<bool> {
    let pressure = RawNamedHistoryPressure::FundedNamedTurn {
        file_floor, selected_discard: runtime.named_volume_retirement_pending,
    };
    match select(runtime, false, pressure, MAX_ROOT_BIRTHS, None, None, &[], &mut |_, _| false) {
        Ok(Some((bytes, _))) if bytes > 0 => {
            runtime.named_volume_retirement_pending = false;
            Ok(true)
        }
        Ok(_) | Err(VolumeRetirementScanError::Deferred) => Ok(false),
        Err(VolumeRetirementScanError::Untrusted(error)) => Err(error),
    }
}

pub(super) fn checkpoint_for_volume_claim(runtime: &mut PoolRuntime, demand: u64, bounded_discard: bool) -> Result<bool> {
    let pressure = if bounded_discard { RawNamedHistoryPressure::BoundedDiscard } else { RawNamedHistoryPressure::Bytes };
    match select(runtime, false, pressure, MAX_ROOT_BIRTHS, Some(demand), None, &[], &mut |_, _| false) {
        Ok(Some((bytes, _))) if bytes != 0 => Ok(true),
        Ok(_) | Err(VolumeRetirementScanError::Deferred) => Ok(false),
        Err(VolumeRetirementScanError::Untrusted(error)) => Err(error),
    }
}

pub(super) fn verify_omissions_unreachable(
    runtime: &PoolRuntime,
    entries: &[(ObjectKey, &[u8])],
) -> Result<()> {
    let scan = || -> RetirementScanResult<bool> {
        let mut protected = DatasetRetirementGraph::new(MAX_GRAPH_KEYS);
        protected.add_roots(&runtime.pool, &runtime.root, false)?;
        let pins = runtime.volume_read_pins.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if pins.roots.len() > MOUNTED_RELEASE_SCAN_LIMIT {
            return Err(VolumeRetirementScanError::Deferred);
        }
        // This publisher owns new read pins. A concurrent drop is harmless.
        for pin in pins.roots.values().copied() {
            protected.add_volume(&runtime.pool, pin, false)?;
        }
        drop(pins);
        let mut remaining = MAX_GRAPH_KEYS as u64;
        for cursor in runtime.root.volume_reclaim_cursors.iter() {
            if cursor.next_index < cursor.candidate_count {
                remaining = remaining.checked_sub(cursor.candidate_count)
                    .ok_or(VolumeRetirementScanError::Deferred)?;
                let keys = load_volume_reclaim_plan(&runtime.pool, cursor.plan)?;
                if keys.len() as u64 != cursor.candidate_count {
                    return Err(PoolRuntimeError::CorruptRoot("volume-reclaim plan count differs from its cursor").into());
                }
                for key in keys { protected.nominate(key)?; }
            }
            protected.nominate(cursor.plan.object_key)?;
        }
        Ok(entries.iter().all(|(key, _)| !protected.keys.contains(key)))
    };
    match scan() {
        Ok(true) => Ok(()),
        Ok(false) => Err(PoolRuntimeError::CorruptRoot("selected root still needs the omitted reclaim page")),
        Err(VolumeRetirementScanError::Untrusted(error)) => Err(error),
        Err(VolumeRetirementScanError::Deferred) => Err(StoreError::NoSpace.into()),
    }
}

fn select(
    runtime: &mut PoolRuntime,
    can_drain_selected_cursor: bool,
    pressure: RawNamedHistoryPressure,
    root_birth_limit: usize,
    demand: Option<u64>,
    latest: Option<ObjectKey>,
    files: &[ObjectKey],
    permits_file_payload: &mut impl FnMut(ObjectKey, &[u8]) -> bool,
) -> RetirementScanResult<Option<(u64, Vec<ObjectKey>)>> {
    if runtime.root.generation == 0 { return Ok(None); }
    let mut protected = DatasetRetirementGraph::new(MAX_GRAPH_KEYS);
    protected.add_roots(&runtime.pool, &runtime.root, false)?;
    // The owner serializes pin creation and advancement. Concurrent drops
    // only make this snapshot conservative.
    let pins = runtime.volume_read_pins.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if pins.roots.len() > MOUNTED_RELEASE_SCAN_LIMIT {
        return Err(VolumeRetirementScanError::Deferred);
    }
    let detached = pins.roots.values().copied()
        .filter(|pin| !protected.volume_roots.contains(&pin.object_key))
        .collect::<Vec<_>>();
    // Mounted singletons and complete mirrors can drain the existing cursor.
    // Standalone and offline callers must keep the original nominations.
    if !can_drain_selected_cursor && !detached.is_empty() {
        return Ok(None);
    }
    if !detached.is_empty()
        && (runtime.root.dataset_roots.len().saturating_add(pins.roots.len()) > MOUNTED_RELEASE_SCAN_LIMIT
            || protected.keys.len().saturating_add(runtime.root.volume_reclaim_cursors.len())
                > MOUNTED_RELEASE_SCAN_LIMIT - 2)
    {
        // Do not turn an over-budget pin into a cursor that this owner
        // cannot drain. Also leave room for the new plan and Pool root.
        return Err(VolumeRetirementScanError::Deferred);
    }
    drop(pins);
    let mut held = DatasetRetirementGraph::new(MOUNTED_RELEASE_SCAN_LIMIT);
    for &pin in &detached {
        held.add_volume(&runtime.pool, pin, false)?;
    }
    if !detached.is_empty() {
        // Keep the existing guard before mounted cursor publication. The
        // standalone owner already deferred detached views above.
        protected.verify_pack_ranges(&runtime.pool)?;
        held.verify_pack_ranges(&runtime.pool)?;
    }
    // A selected graph can nominate its own later retirement when it stops
    // retaining a key. The detached keys have no such future root.
    let mut unowned: BTreeSet<_> = held.keys.difference(&protected.keys).copied().collect();
    let mut remaining_plan_keys = MAX_GRAPH_KEYS as u64;
    for cursor in runtime.root.volume_reclaim_cursors.iter() {
        protected.nominate(cursor.plan.object_key)?;
        // A separate durable lifecycle still owns this plan. Charge the
        // whole plan before reading it, including already handed-off rows.
        if cursor.next_index < cursor.candidate_count {
            remaining_plan_keys = remaining_plan_keys.checked_sub(cursor.candidate_count)
                .ok_or(VolumeRetirementScanError::Deferred)?;
            let keys = load_volume_reclaim_plan(&runtime.pool, cursor.plan)?;
            if keys.len() as u64 != cursor.candidate_count {
                return Err(PoolRuntimeError::CorruptRoot(
                    "volume-reclaim plan count differs from its cursor",
                ).into());
            }
            for (index, key) in keys.into_iter().enumerate() {
                protected.nominate(key)?;
                if index as u64 >= cursor.next_index {
                    unowned.remove(&key);
                }
            }
        }
    }
    for key in held.keys {
        protected.nominate(key)?;
    }
    if let Some(&reference) = detached.first().filter(|_| !unowned.is_empty()) {
        if runtime.root.volume_reclaim_cursors.len() >= MAX_PENDING_VOLUME_RECLAIM_PLANS
            || unowned.len() as u64 > remaining_plan_keys
        {
            return Err(VolumeRetirementScanError::Deferred);
        }
        // Select the ordinary release cursor *before* admitting an inventory
        // that could discard its historical nominations. A cut before the
        // cursor keeps the ancestry, and a cut after it can use the cursor.
        let mut next = runtime.root.clone();
        next.generation = next_generation(next.generation)?;
        let candidates: Vec<_> = unowned.into_iter().collect();
        match runtime.publish_nonempty_volume_reclaim_plans(reference, next, &candidates) {
            Ok(keys) => {
                for key in keys {
                    protected.nominate(key)?;
                }
            }
            Err(PoolRuntimeError::Store(StoreError::NoSpace)) => return Err(VolumeRetirementScanError::Deferred),
            Err(error) => return Err(error.into()),
        }
    }
    let mirror = runtime.pool.has_complete_raw_protection_mirror();
    let mut historical = DatasetRetirementGraph::new(MAX_GRAPH_KEYS);
    historical.reclaim_digests = mirror.then(BTreeMap::new);
    let held = if mirror { runtime.held_administrative_payload_bytes()? } else { 0 };
    let expected = runtime.selected_canonical_predecessor_digest()?;
    let generation = runtime.root.generation;
    let selection = runtime.pool.begin_raw_named_retirement_with_pressure(
        root_birth_limit,
        expected,
        demand,
        pressure,
        |pool, bytes| -> RetirementScanResult<()> {
            let root = decode_pool_root(bytes)?;
            if root.generation >= generation || root.replicated_volume.is_some() {
                return Err(PoolRuntimeError::CorruptRoot("unexpected historical Pool root").into());
            }
            historical.add_roots(pool, &root, true)
        },
    )?;
    let Some(selection) = selection else { return Ok(None); };
    historical.keys.retain(|key| include!("named_raw_candidate.inc"));
    let files: Vec<_> = files.iter().copied().filter(|key| !protected.keys.contains(key)).collect();
    let prepares = historical.reclaim_digests.as_ref().map(|digests| {
        tidefs_local_object_store::pool::NamedReclaimPrepares {
            digests,
            selected_frontiers: &runtime.root.member_next_records,
            held_append_bytes: held,
        }
    });
    Ok(Some(selection.select(&historical.keys, prepares, latest, &files, permits_file_payload, |pool| -> RetirementScanResult<()> {
        if detached.is_empty() {
            protected.verify_pack_ranges(pool)?;
        }
        Ok(())
    })?))
}

/// Scan the same typed graph that protects named raw retirement. Only
/// selected roots and live pins matter after exact singleton selection is
/// confirmed; older append nominations are not cold recovery authorities.
#[cfg(target_os = "linux")]
pub(super) fn named_pack_is_reachable(runtime: &PoolRuntime, key: ObjectKey) -> Result<bool> {
    let pins = runtime.volume_read_pins.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if pins.roots.len().saturating_add(runtime.root.dataset_roots.len()) > MOUNTED_RELEASE_SCAN_LIMIT {
        return Err(PoolRuntimeError::InvalidVolume("named pack retirement exceeds the root scan budget"));
    }
    let held = pins.roots.values().copied().collect::<Vec<_>>();
    drop(pins);
    let scan = || -> RetirementScanResult<bool> {
        let mut live = DatasetRetirementGraph::new(MOUNTED_RELEASE_SCAN_LIMIT);
        // A single-key probe needs the authenticated metadata walk, not
        // a list of unrelated raw keys or pack ranges to verify for reuse.
        live.named_pack_target = Some(key);
        live.add_roots(&runtime.pool, &runtime.root, false)?;
        // No new pin or advancement is possible under this owner. A
        // concurrent drop only makes this observation conservative.
        for root in held {
            live.add_volume(&runtime.pool, root, false)?;
        }
        Ok(live.named_pack_reachable)
    };
    match scan() {
        Ok(reachable) => Ok(reachable),
        Err(VolumeRetirementScanError::Untrusted(error)) => Err(error),
        Err(VolumeRetirementScanError::Deferred) => Err(PoolRuntimeError::InvalidVolume(
            "named pack retirement exceeds the graph scan budget",
        )),
    }
}

enum VolumeRetirementScanError {
    Deferred,
    Untrusted(PoolRuntimeError),
}

impl From<PoolRuntimeError> for VolumeRetirementScanError {
    fn from(error: PoolRuntimeError) -> Self {
        Self::Untrusted(error)
    }
}

impl From<StoreError> for VolumeRetirementScanError {
    fn from(error: StoreError) -> Self {
        Self::Untrusted(error.into())
    }
}

type RetirementScanResult<T> = std::result::Result<T, VolumeRetirementScanError>;

struct DatasetRetirementGraph {
    key_limit: usize,
    named_pack_target: Option<ObjectKey>,
    named_pack_reachable: bool,
    keys: BTreeSet<ObjectKey>,
    volume_roots: BTreeSet<ObjectKey>,
    seen: BTreeMap<ObjectKey, [u8; 32]>,
    reclaim_digests: Option<BTreeMap<ObjectKey, [u8; 32]>>,
    packs: BTreeSet<(ObjectKey, u16, u16, [u8; 32])>,
}

impl DatasetRetirementGraph {
    fn new(key_limit: usize) -> Self {
        Self {
            key_limit, named_pack_target: None, named_pack_reachable: false,
            keys: BTreeSet::new(),
            reclaim_digests: None,
            volume_roots: BTreeSet::new(), seen: BTreeMap::new(), packs: BTreeSet::new(),
        }
    }

    fn nominate(&mut self, key: ObjectKey) -> RetirementScanResult<()> {
        if self.keys.insert(key) && self.keys.len() > self.key_limit {
            return Err(VolumeRetirementScanError::Deferred);
        }
        Ok(())
    }

    fn verify_pack_ranges(&self, pool: &Pool) -> RetirementScanResult<()> {
        #[cfg(target_os = "linux")]
        pool.verify_named_pack_allocations(&self.packs)?;
        #[cfg(not(target_os = "linux"))]
        if !self.packs.is_empty() {
            let _ = pool;
            return Err(PoolRuntimeError::InvalidVolume("selected pack requires Linux").into());
        }
        Ok(())
    }

    fn add_roots(&mut self, pool: &Pool, root: &CanonicalPoolRoot, historical: bool) -> RetirementScanResult<()> {
        for (&id, &digest) in root.filesystem_reclaim_indexes.iter() {
            let key = filesystem_reclaim_index_key(id, &digest);
            let Some(index) = self.metadata(pool, key, digest, historical)? else {
                continue;
            };
            if let Some(digests) = &mut self.reclaim_digests { digests.insert(key, digest); }
            // A selected index marks every page, even a page shared across
            // many publications. Only exact receipt-backed pairs can be omitted.
            for (_, digest) in filesystem_reclaim_index::rows(&index)? {
                let key = filesystem_reclaim_index::page_key(id, digest);
                self.nominate(key)?;
                if let Some(digests) = &mut self.reclaim_digests { digests.insert(key, *digest); }
            }
        }
        for r in root.dataset_roots.values() {
            match r.kind {
                DatasetRootKind::Filesystem => {
                    // Neither file objects nor their lifecycle belong to this scan.
                    if !historical {
                        self.nominate(r.object_key)?;
                    }
                }
                DatasetRootKind::Volume => self.add_volume(pool, r, historical)?,
                DatasetRootKind::Snapshot => {
                    let Some(bytes) = self.metadata(pool, r.object_key, r.digest, historical)? else {
                        continue;
                    };
                    let snapshot = decode_snapshot_root(&bytes)?;
                    if snapshot.snapshot_generation != r.semantic_generation {
                        return Err(PoolRuntimeError::InvalidSnapshot(
                            "snapshot generation differs from its typed reference",
                        ).into());
                    }
                    let source = snapshot.source_reference;
                    match source.kind {
                        DatasetRootKind::Volume => self.add_volume(pool, source, historical)?,
                        DatasetRootKind::Filesystem => {
                            // The descriptor is a Pool-owned object. Its source
                            // and descendants still retire through the filesystem.
                            if !historical {
                                self.nominate(source.object_key)?;
                            }
                        }
                        DatasetRootKind::Snapshot => return Err(PoolRuntimeError::CorruptRoot(
                            "snapshot retained another snapshot descriptor",
                        ).into()),
                    }
                }
            }
        }
        Ok(())
    }

    fn metadata(
        &mut self, pool: &Pool, key: ObjectKey, digest: [u8; 32], historical: bool,
    ) -> RetirementScanResult<Option<Vec<u8>>> {
        if let Some(&known) = self.seen.get(&key) {
            if known != digest {
                return Err(PoolRuntimeError::CorruptRoot("retirement reference digest differs").into());
            }
            return Ok(None);
        }
        if self.seen.len() == self.key_limit {
            return Err(VolumeRetirementScanError::Deferred);
        }
        self.seen.insert(key, digest);
        let Some((bytes, actual)) = pool.get_with_payload_digest(DeviceIoClass::Data, key)? else {
            // Lifecycle reclaim may already have removed this older graph.
            return if historical { Ok(None) } else {
                Err(PoolRuntimeError::CorruptRoot("retained retirement graph object is missing").into())
            };
        };
        if actual != digest {
            return Err(PoolRuntimeError::CorruptRoot("retirement metadata digest differs").into());
        }
        self.nominate(key)?;
        Ok(Some(bytes))
    }

    fn add_volume(&mut self, pool: &Pool, r: DatasetRootRef, historical: bool) -> RetirementScanResult<()> {
        self.volume_roots.insert(r.object_key);
        let Some(bytes) = self.metadata(pool, r.object_key, r.digest, historical)? else {
            return Ok(());
        };
        let volume = decode_volume_root(&bytes)?;
        if let Some(map) = volume.map_root {
            self.add_map(pool, map, volume.geometry.map_level(), historical)?;
        }
        Ok(())
    }

    fn add_map(&mut self, pool: &Pool, r: ImmutableObjectRef, level: u8, historical: bool) -> RetirementScanResult<()> {
        let Some(bytes) = self.metadata(pool, r.object_key, r.digest, historical)? else {
            return Ok(());
        };
        let node = decode_volume_map_node(&bytes)?;
        if node.level != level {
            return Err(PoolRuntimeError::CorruptRoot("retirement map level differs").into());
        }
        for &child in node.children.values() {
            if level != 0 {
                self.add_map(pool, child, level - 1, historical)?;
                continue;
            }
            let Some(leaf) = self.metadata(pool, child.object_key, child.digest, historical)? else {
                continue;
            };
            for span in volume_ranges::decode(&leaf)? {
                if let Some(page) = span.pack_page {
                    if historical {
                        continue;
                    }
                    if let Some(target) = self.named_pack_target {
                        self.named_pack_reachable |= include!("named_pack_target_matches.inc");
                        continue;
                    }
                    // Raw reclaim collects the exact ranges it must verify.
                    if self.packs.insert((
                        span.reference.object_key, page, span.object_blocks, span.reference.digest,
                    )) {
                        if self.packs.len() > self.key_limit.min(MOUNTED_RELEASE_SCAN_LIMIT) {
                            return Err(VolumeRetirementScanError::Deferred);
                        }
                    }
                } else if include!("named_pack_charge_raw_payload.inc") {
                    self.nominate(span.reference.object_key)?;
                }
            }
        }
        Ok(())
    }
}
