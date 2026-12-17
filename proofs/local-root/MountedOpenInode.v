(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat.

(* The allocated inode table already owns retained unlinked files. Paths and
   link counts are not inputs to a file OPEN for an already resolved node. *)
Inductive kind := File | Directory.
Inductive reply := NoEntry | IsDirectory | Opened (inode : nat).
Definition body_table := nat -> nat.

Definition open_file (allocated : nat -> option kind) (bodies : body_table)
    (requested : nat) (truncate : bool) : reply * body_table :=
  match allocated requested with
  | None => (NoEntry, bodies)
  | Some Directory => (IsDirectory, bodies)
  | Some File =>
      (Opened requested,
       if truncate then fun i => if Nat.eqb requested i then 0 else bodies i
       else bodies)
  end.

Theorem open_truncates_only_requested_inode :
  forall allocated bodies requested sibling,
    allocated requested = Some File -> requested <> sibling ->
    let '(result, next) := open_file allocated bodies requested true in
    result = Opened requested /\ next requested = 0 /\ next sibling = bodies sibling.
Proof.
  intros allocated bodies requested sibling Hlive Hdistinct.
  unfold open_file. rewrite Hlive, Nat.eqb_refl.
  apply Nat.eqb_neq in Hdistinct. now rewrite Hdistinct.
Qed.

Theorem missing_or_directory_preserves_bodies :
  forall allocated bodies requested truncate,
    allocated requested <> Some File ->
    snd (open_file allocated bodies requested truncate) = bodies.
Proof.
  intros allocated bodies requested truncate Hnot.
  unfold open_file. destruct (allocated requested) as [[|]|]; simpl; congruence.
Qed.

Theorem read_open_preserves_bodies :
  forall allocated bodies requested,
    snd (open_file allocated bodies requested false) = bodies.
Proof. intros. unfold open_file. now destruct (allocated requested) as [[|]|]. Qed.

Print Assumptions open_truncates_only_requested_inode.
Print Assumptions missing_or_directory_preserves_bodies.
Print Assumptions read_open_preserves_bodies.

Inductive inode_observation := Live (size : nat) | Absent | IoFailure.

Definition select_attributes (live : inode_observation) (saved_at_unlink : option nat)
    : inode_observation :=
  match live, saved_at_unlink with
  | Absent, Some size => Live size
  | _, _ => live
  end.

Theorem removed_name_cannot_mask_live_attrs_or_io :
  forall size saved,
    select_attributes (Live size) saved = Live size /\
    select_attributes IoFailure saved = IoFailure.
Proof. intros. split; reflexivity. Qed.

Theorem saved_attrs_are_only_for_absence :
  forall live saved, select_attributes live saved <> live -> live = Absent.
Proof. intros [size| |] saved H; cbn in H; congruence. Qed.

Print Assumptions removed_name_cannot_mask_live_attrs_or_io.
Print Assumptions saved_attrs_are_only_for_absence.

(* OPEN used to compute a full inode state and the pending bit before
   selecting a reply. Only the presence of a writer can affect this
   decision. Local includes the existing fixed-import eligibility test. *)
Definition eager_keep (writeback direct local readable writable writer
                       relative pending active : bool) :=
  if writeback then
    if direct then false else
    if writable then true else
    if readable then
      if writer then true else if relative then negb pending else negb active
    else true
  else local.

Inductive page_choice := Decided (keep : bool) | CheckWriter.
Definition open_choice (writeback direct local readable writable
                        relative pending active : bool) :=
  if writeback then
    if direct then Decided false else
    if writable then Decided true else
    if readable then
      if (if relative then pending else active) then CheckWriter else Decided true
    else Decided true
  else Decided local.
Definition resolve_choice choice (writer : bool) :=
  match choice with Decided keep => keep | CheckWriter => writer end.
Theorem same_open_pages w d l r a h t p u :
  resolve_choice (open_choice w d l r a t p u) h = eager_keep w d l r a h t p u.
Proof.
  destruct w; [|reflexivity]. destruct d; [reflexivity|].
  destruct a; [reflexivity|]. destruct r; [|reflexivity].
  now destruct t, p, u, h.
Qed.
Theorem local_open_no_writer_check d l r a t p u :
  open_choice false d l r a t p u = Decided l.
Proof. reflexivity. Qed.
Theorem writeback_reader_needs_writer_only_for_atime t p u :
  open_choice true false false true false t p u = CheckWriter <->
    (if t then p else u) = true.
Proof. destruct t, p, u; simpl; intuition congruence. Qed.
Print Assumptions same_open_pages.
Print Assumptions local_open_no_writer_check.
Print Assumptions writeback_reader_needs_writer_only_for_atime.

(* After validating and removing a handle, only a resident zero-link
   record can require finalization. None in the outer option means that
   the owner could not be sampled without waiting. The ordinary path
   checks the current record again after the handle search. *)
Definition orphan_candidate (links : option nat) : bool :=
  match links with Some 0 => true | _ => false end.
Definition search_handles (sample : option (option nat)) : bool :=
  match sample with None => true | Some links => orphan_candidate links end.
Definition last_orphan (other : bool) (links : option nat) : bool :=
  if other then false else orphan_candidate links.
Definition release_candidate sample other current : bool :=
  if search_handles sample then last_orphan other current else false.

Theorem busy_owner_uses_existing_release other current :
  release_candidate None other current = last_orphan other current.
Proof. reflexivity. Qed.
Theorem sampled_release_same_decision links other :
  release_candidate (Some links) other links = last_orphan other links.
Proof. now destruct links as [[|n]|], other. Qed.
Theorem shared_handle_prevents_finalization sample current :
  release_candidate sample true current = false.
Proof. unfold release_candidate. now destruct (search_handles sample). Qed.
Theorem relink_before_final_check n :
  release_candidate (Some (Some 0)) false (Some (S n)) = false.
Proof. reflexivity. Qed.
Print Assumptions busy_owner_uses_existing_release.
Print Assumptions sampled_release_same_decision.
Print Assumptions shared_handle_prevents_finalization.
Print Assumptions relink_before_final_check.

(* Only the fixed local mount can delegate all lock owners to its kernel.
   Direct opens share that authority but still send FLUSH. *)
Definition kernel_locks (local_fixed offered buffered_mount writeback : bool) :=
  andb (andb local_fixed offered) (andb buffered_mount (negb writeback)).
Definition no_flush local_fixed offered buffered_mount writeback keep :=
  andb (kernel_locks local_fixed offered buffered_mount writeback) keep.
Theorem no_flush_only_fixed l o b w k :
  no_flush l o b w k = true -> l = true /\ o = true /\ b = true /\ w = false /\ k = true.
Proof. destruct l, o, b, w, k; simpl; intuition discriminate. Qed.

(* The caller holds a process lock and a description lock. The booleans
   report a surviving process lock, surviving description lock and final
   release. A separate open does not extend the description lifetime. *)
Definition close_locks (kernel skip duplicate : bool) :=
  (andb (negb kernel) skip, duplicate, negb duplicate).
Theorem close_preserves_lock_lifetimes l o b w k dup :
  close_locks (kernel_locks l o b w) (no_flush l o b w k) dup =
  close_locks false false dup.
Proof. unfold no_flush. now destruct (kernel_locks l o b w). Qed.
Theorem daemon_needs_flush_on_duplicate :
  close_locks false true true <> close_locks false false true.
Proof. discriminate. Qed.
Print Assumptions no_flush_only_fixed.
Print Assumptions close_preserves_lock_lifetimes.
Print Assumptions daemon_needs_flush_on_duplicate.

(* A validated descriptor names an inode. Only authenticated hole evidence
   for that inode can authorize the sparse copy, even after its name is reused. *)
Inductive range_observation := HoleLength (length : nat) | Materialized | ReadFailure.

Definition observe_copy_source (observations : nat -> range_observation)
    (opened : nat) := observations opened.

Theorem copy_source_ignores_replacement observations opened replacement length :
  opened <> replacement -> observations opened = HoleLength length ->
  observe_copy_source
    (fun i => if i =? replacement then Materialized else observations i) opened
  = HoleLength length.
Proof.
  intros Different Hole. unfold observe_copy_source.
  now rewrite (proj2 (Nat.eqb_neq _ _) Different), Hole.
Qed.

Theorem copy_source_does_not_mask_read_failure observations opened :
  observations opened = ReadFailure ->
  observe_copy_source observations opened = ReadFailure.
Proof. exact (fun H => H). Qed.

Print Assumptions copy_source_ignores_replacement.
Print Assumptions copy_source_does_not_mask_read_failure.

(* The selected hole edit replaces only the body owned by the destination
   descriptor. Refusal leaves every body unchanged. *)
Definition install_hole_copy (staged : bool) (bodies : body_table)
    (opened updated inode : nat) :=
  if andb staged (opened =? inode) then updated else bodies inode.

Theorem hole_copy_updates_only_open_destination staged bodies opened replacement updated :
  opened <> replacement ->
  install_hole_copy staged bodies opened updated opened =
    (if staged then updated else bodies opened) /\
  install_hole_copy staged bodies opened updated replacement = bodies replacement.
Proof.
  intros Different. unfold install_hole_copy.
  rewrite Nat.eqb_refl, (proj2 (Nat.eqb_neq _ _) Different).
  now destruct staged.
Qed.

Print Assumptions hole_copy_updates_only_open_destination.

(* The adapter need not inspect the handle table for ordinary opens. *)
Definition exclusive_refused (create exclusive already_open : bool) : bool :=
  if create then if exclusive then already_open else false else false.

Theorem skip_ordinary_open_guard create exclusive already_open :
  exclusive_refused create exclusive already_open = (create && exclusive && already_open)%bool.
Proof. now destruct create, exclusive. Qed.

(* Adapter state observed after releasing the handle-table lock. *)
Definition publish_open (handles refs : nat) (unlinked unnamed : bool) :=
  (S handles, S refs, orb unlinked unnamed).

Theorem publish_handle_preserves_ref_count handles refs unlinked unnamed :
  handles = refs ->
  let '(h, r, _) := publish_open handles refs unlinked unnamed in h = r.
Proof. now intros ->. Qed.

Theorem publish_keeps_unlink_obligation handles refs unlinked unnamed :
  let '(_, _, pending) := publish_open handles refs unlinked unnamed in
  pending = true <-> unlinked = true \/ unnamed = true.
Proof. destruct unlinked, unnamed; simpl; intuition discriminate. Qed.

(* One adapter-table transition. Validation occurs before changing either
   table; the engine's release and flushing are outside this model. *)
Definition retire_handle (valid : bool) (refs : nat) (unlinked : bool) :=
  if valid then (Nat.pred refs, (Nat.eqb refs 1 && unlinked)%bool)
  else (refs, false).

Theorem unknown_release_preserves_open_refs refs unlinked :
  retire_handle false refs unlinked = (refs, false).
Proof. reflexivity. Qed.

Theorem release_fences_only_last_unlinked_ref refs unlinked :
  snd (retire_handle true refs unlinked) = true <-> refs = 1 /\ unlinked = true.
Proof. destruct refs as [|[|rest]], unlinked; simpl; intuition discriminate. Qed.

(* The adapter checks access using mode, UID, GID and the current ACL.
   The metadata source and credential rules are unchanged. Stat-only
   fields do not affect that check, and failure never calls engine OPEN. *)
Record permission_fields := {
  access_mode : nat;
  access_uid : nat;
  access_gid : nat;
  access_acl : option (list nat)
}.
Record full_open_stat := {
  stat_permissions : permission_fields;
  stat_size : nat;
  stat_allocated : nat
}.
Inductive metadata_result (A : Type) :=
| MetadataError (errno : nat)
| MetadataFound (value : A).
Arguments MetadataError {A} _.
Arguments MetadataFound {A} _.

Inductive open_permission_step := RefuseMetadata (errno : nat) | RefuseAccess | CheckAndOpen.
Definition open_permission_gate (decide : permission_fields -> bool)
    (metadata : metadata_result permission_fields) : open_permission_step :=
  match metadata with
  | MetadataError errno => RefuseMetadata errno
  | MetadataFound fields => if decide fields then CheckAndOpen else RefuseAccess
  end.
Definition project_open_stat (metadata : metadata_result full_open_stat) :=
  match metadata with
  | MetadataError errno => MetadataError errno
  | MetadataFound stat => MetadataFound (stat_permissions stat)
  end.
Definition open_full_stat_gate (decide : permission_fields -> bool)
    (metadata : metadata_result full_open_stat) : open_permission_step :=
  match metadata with
  | MetadataError errno => RefuseMetadata errno
  | MetadataFound stat => if decide (stat_permissions stat) then CheckAndOpen else RefuseAccess
  end.

Theorem same_open_permission_step decide stat projected :
  projected = project_open_stat stat ->
  open_permission_gate decide projected = open_full_stat_gate decide stat.
Proof. intros ->. now destruct stat. Qed.

Print Assumptions same_open_permission_step.
