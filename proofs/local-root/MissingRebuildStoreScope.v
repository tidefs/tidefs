(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Arith Bool Lia.

(* Begin can activate the rebuild scope only after the actual Pool validates
   the survivor, exact topology, and receipt authority. This is the handle
   admission gate, not authority to bypass receipt validation or the kernel's
   namespace access mode. The live owner serializes the rebuild call. *)
Inductive Access := Writable | ReadOnly | RebuildOnly.

Record PoolScope := scope { access : Access; armed : bool }.

Definition begin (p : PoolScope) (validated : bool) : PoolScope :=
  match access p with
  | RebuildOnly => scope RebuildOnly (armed p || validated)
  | _ => p
  end.

Definition finish (p : PoolScope) := scope (access p) false.

Definition mutable_store (p : PoolScope) :=
  match access p with
  | Writable => true
  | _ => armed p
  end.

Definition namespace_write (p : PoolScope) :=
  match access p with Writable => true | _ => false end.

Definition coherent (p : PoolScope) := armed p = true -> access p = RebuildOnly.

Theorem no_readonly_handle_without_scope p :
  coherent p -> access p = ReadOnly -> mutable_store p = false.
Proof. unfold coherent. destruct p as [[] []]; cbn; intuition discriminate. Qed.

Theorem validated_rebuild_stages_roots_without_writable_namespace :
  let p := begin (scope RebuildOnly false) true in
  mutable_store p = true /\ namespace_write p = false.
Proof. split; reflexivity. Qed.

Theorem refused_rebuild_cannot_stage_roots :
  mutable_store (begin (scope RebuildOnly false) false) = false.
Proof. reflexivity. Qed.

Theorem ending_rebuild_revokes_store_handle p :
  access p = RebuildOnly -> mutable_store (finish p) = false.
Proof. destruct p as [[] []]; cbn; congruence. Qed.

Theorem ordinary_writable_handle_unchanged p :
  access p = Writable -> mutable_store p = true.
Proof. destruct p as [[] []]; cbn; congruence. Qed.

Print Assumptions no_readonly_handle_without_scope.
Print Assumptions validated_rebuild_stages_roots_without_writable_namespace.
Print Assumptions refused_rebuild_cannot_stage_roots.
Print Assumptions ending_rebuild_revokes_store_handle.
Print Assumptions ordinary_writable_handle_unchanged.


(* The caller holds the same exclusive rebuild turn from quoting the
   selected grants/claim to testing both member tails and writing labels.
   Compatibility stores provide no raw quote. Raw fresh selection must
   fund at least the existing nonzero floor and the provided admission
   minimum. Finishing already selected labels is never a new selection. *)
Inductive FinishAction := KeepPending | SelectSuccessor | FinishSelected.

Definition finish_action (selected : bool) (raw_credit : option nat) (demand : nat) : FinishAction :=
  if selected then FinishSelected else
    match raw_credit with
    | Some n => if Nat.leb (Nat.max 1 demand) n then SelectSuccessor else KeepPending
    | None => SelectSuccessor
    end.

Theorem unfunded_raw_credit_keeps_the_predecessor n demand :
  n < Nat.max 1 demand -> finish_action false (Some n) demand = KeepPending.
Proof. unfold finish_action. intros H. apply Nat.leb_gt in H. now rewrite H. Qed.

Theorem selecting_raw_successor_funds_minimum warm cold demand :
  finish_action false (Some (Nat.min warm cold)) demand = SelectSuccessor ->
  Nat.max 1 demand <= warm /\ Nat.max 1 demand <= cold.
Proof.
  unfold finish_action. destruct (Nat.leb (Nat.max 1 demand) (Nat.min warm cold)) eqn:E;
    [intros _; apply Nat.leb_le in E; now apply Nat.min_glb_iff in E | discriminate].
Qed.

Theorem finishing_a_selected_successor_is_not_new_selection credit demand :
  finish_action true credit demand = FinishSelected.
Proof. reflexivity. Qed.

Print Assumptions unfunded_raw_credit_keeps_the_predecessor.
Print Assumptions selecting_raw_successor_funds_minimum.
Print Assumptions finishing_a_selected_successor_is_not_new_selection.

(* The cold retry enumerates live receipt keys before examining history.
   Filesystem root reconciliation may install successor receipts, but the
   derivative reclaim queue cannot remove either era's index entry under
   the armed owner. This is a conservative hold, not an assertion that
   all immutable objects are reachable from the new filesystem root. *)
Definition may_drain_subjects p :=
  match access p with Writable => true | _ => false end.

Section RetryInventory.
  Variable Subject : Type.
  Variable admitted : Subject -> Prop.
  Variable pending : Subject -> Prop.
  Definition live_after_drain p subject :=
    admitted subject /\ (may_drain_subjects p = true -> ~ pending subject).

  Theorem rebuild_root_maintenance_preserves_retry_inventory p subject :
    access p = RebuildOnly ->
    (live_after_drain p subject <-> admitted subject).
  Proof. intros H. unfold live_after_drain, may_drain_subjects. rewrite H.
    intuition discriminate. Qed.

  Theorem mounted_writable_still_drains_pending p subject :
    access p = Writable -> pending subject -> ~ live_after_drain p subject.
  Proof. intros H Q [_ D]. refine (D _ Q). unfold may_drain_subjects. now rewrite H. Qed.
End RetryInventory.

Print Assumptions rebuild_root_maintenance_preserves_retry_inventory.
Print Assumptions mounted_writable_still_drains_pending.

(* One retaining checkpoint on the short survivor is a Store selection,
   not a Pool topology publication. Object and receipt births are abstract
   unlocated values: the on-media checksum, key, sequence, and payload
   must agree on every retained birth, even if its address changes.
   Verify the exact predecessor and disjoint staging separately (see
   RawRelocationStaging). These assumptions exclude receipt retirement,
   forgotten pins, or a staged write that overwrites predecessor bytes. *)
Section RetainingSuccessorWindow.
  Variable Birth : Type.
  Variable before after : Birth -> Prop.
  Hypothesis preserves_required_birth : forall birth,
      before birth -> after birth.

  Inductive Inventory : Type := Predecessor | FirstSelector | BothSelectors.

  Definition surviving_birth step :=
    match step with Predecessor => before | _ => after end.

  Definition take_retaining_turn p selected grant survivor_short peer_funded :=
    match access p with
    | RebuildOnly => armed p && negb selected && grant && survivor_short && peer_funded
    | _ => false
    end.

  Definition quote_after_turn p step (final_credit : option nat) demand :=
    if armed p && match step with BothSelectors => true | _ => false end
    then finish_action false final_credit demand
    else KeepPending.

  Theorem retaining_checkpoint_keeps_predecessor_birth step birth :
    before birth -> surviving_birth step birth.
  Proof. destruct step; cbn; auto. Qed.

  Theorem retaining_turn_is_scoped p selected grant survivor_short peer_funded :
    take_retaining_turn p selected grant survivor_short peer_funded = true ->
    armed p = true /\ access p = RebuildOnly /\ namespace_write p = false /\
    selected = false /\ grant = true /\ survivor_short = true /\ peer_funded = true.
  Proof. destruct p as [[] []], selected, grant, survivor_short, peer_funded;
    cbn; intuition discriminate. Qed.

  Theorem uncertain_inventory_selector_cannot_cut_over p step credit demand :
    step <> BothSelectors -> quote_after_turn p step credit demand = KeepPending.
  Proof. destruct p as [a []], step; cbn; intuition congruence. Qed.

  Theorem relocated_raw_successor_is_requoted p step warm cold demand :
    quote_after_turn p step (Some (Nat.min warm cold)) demand = SelectSuccessor ->
    step = BothSelectors /\ Nat.max 1 demand <= warm /\ Nat.max 1 demand <= cold.
  Proof.
    destruct p as [a []], step; cbn; try discriminate.
    intros H. split; [reflexivity |]. now apply selecting_raw_successor_funds_minimum.
  Qed.
End RetainingSuccessorWindow.

Print Assumptions retaining_checkpoint_keeps_predecessor_birth.
Print Assumptions retaining_turn_is_scoped.
Print Assumptions uncertain_inventory_selector_cannot_cut_over.
Print Assumptions relocated_raw_successor_is_requoted.

(* The cold reference request starts at offset zero in an empty file.
   Each chunk includes its payload record, receipt framing and one
   manifest entry. The base is the empty manifest plus the canonical
   root repriced on the joined roster, not the cached predecessor price.
   Other mandatory appends outside this funded claim need a separate
   proof or carrier observation. *)
Definition fresh_file_turn base whole full tail := base + whole * full + tail.
Definition rebuilt_turn held manifest joined_root whole full tail :=
  held + fresh_file_turn (manifest + joined_root) whole full tail.

Theorem rebuilt_writable_selection_covers_reference_writer
    warm cold held manifest joined_root whole full tail :
  finish_action false (Some (Nat.min warm cold))
    (rebuilt_turn held manifest joined_root whole full tail) = SelectSuccessor ->
  fresh_file_turn (manifest + joined_root) whole full tail <= cold - held.
Proof.
  intros H. apply selecting_raw_successor_funds_minimum in H.
  destruct H as [_ H]. unfold rebuilt_turn in H.
  pose proof (Nat.le_max_r 1 (held + fresh_file_turn
    (manifest + joined_root) whole full tail)). lia.
Qed.

Print Assumptions rebuilt_writable_selection_covers_reference_writer.
