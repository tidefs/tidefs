(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Arith Bool Lia List.

(* Addresses are blocks. Reads come from an exact, previously selected map.
   Replacing a boundary span removes its suffix without copying payload. *)
Definition shrink (limit : nat) (old : nat -> nat) (block : nat) : nat :=
  if block <? limit then old block else 0.

Lemma retained_prefix_exact limit old block :
  block < limit -> shrink limit old block = old block.
Proof. intro H. unfold shrink. now rewrite (proj2 (Nat.ltb_lt _ _) H). Qed.

Lemma regrown_suffix_is_zero limit old block :
  limit <= block -> shrink limit old block = 0.
Proof. intro H. unfold shrink. now rewrite (proj2 (Nat.ltb_ge _ _) H). Qed.

(* An exact Pool plan covers immutable dependencies and selection. Admission
   also withholds outstanding claims and durable file reservations. No
   on-media effect is allowed before admission. The model assumes an
   exclusive author and that the Pool implements exact placement and the
   existing ordered root selector; it does not model I/O error rollback. *)
Inductive phase := Refused | Prepared | Selected.
Definition admission credit protected maps semantic root : bool :=
  protected + maps + semantic + root <=? credit.
Definition step credit protected maps semantic root (ready selected : bool) : phase :=
  if admission credit protected maps semantic root && ready
  then if selected then Selected else Prepared
  else Refused.
Definition appended p := match p with Refused => false | _ => true end.
Definition visible p (old next : nat) :=
  match p with Selected => next | _ => old end.

(* The offline path prepares metadata after live routing but before it may
   claim the exported Pool. Setup failure returns only a refusal. *)
Inductive offline_resize_setup_result := ClaimForResize | RefuseResizeJson | RefuseResizeText.
Definition offline_resize_setup (prepared json : bool) :=
  if prepared then ClaimForResize else if json then RefuseResizeJson else RefuseResizeText.

Theorem failed_metadata_setup_refuses_resize_before_claim json :
  offline_resize_setup false json = (if json then RefuseResizeJson else RefuseResizeText).
Proof. reflexivity. Qed.

Print Assumptions failed_metadata_setup_refuses_resize_before_claim.

(* On exported members this gate runs after typed source lookup under the
   import claim. The writer applies the same check to recovered geometry. *)
Definition resize_geometry_valid (current requested : nat) (aligned : bool) :=
  negb (requested =? 0) && aligned && negb (requested =? current).

Lemma invalid_offline_resize_geometry_never_opens_writer current requested aligned :
  requested = 0 \/ aligned = false \/ requested = current ->
  resize_geometry_valid current requested aligned = false.
Proof.
  intros [-> | [-> | ->]]; unfold resize_geometry_valid.
  - reflexivity.
  - destruct (requested =? 0); reflexivity.
  - now rewrite Nat.eqb_refl, andb_false_r.
Qed.

Print Assumptions invalid_offline_resize_geometry_never_opens_writer.

(* Writable recovery may select a different committed catalog. Each view
   must allow writes before moving to the next phase. *)
Definition admits_resize (valid read_only : bool) := valid && negb read_only.

Theorem read_only_refuses_resize valid : admits_resize valid true = false.
Proof. destruct valid; reflexivity. Qed.

Theorem resize_requires_both_writable_views valid inspected recovered :
  admits_resize (admits_resize valid inspected) recovered = true ->
  inspected = false /\ recovered = false.
Proof. destruct valid, inspected, recovered; simpl; intuition discriminate. Qed.

(* An ordinary resize cannot change the root of the enrolled dataset.
   A binding for a sibling does not revoke local authority over this target. *)
Definition admits_ordinary_resize (valid : bool) (bound : option nat) (target : nat) :=
  valid && match bound with Some dataset => negb (dataset =? target) | None => true end.

Theorem voter_bound_resize_refuses_before_activation valid target :
  admits_ordinary_resize valid (Some target) target = false.
Proof. unfold admits_ordinary_resize. now rewrite Nat.eqb_refl, andb_false_r. Qed.

Theorem sibling_binding_does_not_block_resize valid sibling target :
  sibling <> target -> admits_ordinary_resize valid (Some sibling) target = valid.
Proof.
  intro distinct. unfold admits_ordinary_resize.
  now rewrite (proj2 (Nat.eqb_neq _ _) distinct), andb_true_r.
Qed.

(* Growth retains the old map, either directly or below a new entry node.
   A sparse volume has no map to read. A referenced node must authenticate
   in the read-only inspection and again in the recovered view. *)
Definition verified_growth_map (node : option bool) :=
  match node with None => true | Some valid => valid end.

Theorem unreadable_map_refuses_growth_before_activation :
  verified_growth_map (Some false) = false.
Proof. reflexivity. Qed.

Theorem unreadable_recovered_map_cannot_publish_growth
    credit protected maps semantic root old new selected :
  let resize := step credit protected maps semantic root
                     (verified_growth_map (Some false)) selected in
  appended resize = false /\ visible resize old new = old.
Proof. unfold step. cbn. now rewrite andb_false_r. Qed.

Print Assumptions unreadable_recovered_map_cannot_publish_growth.

Lemma unfunded_resize_does_not_append credit protected maps semantic root ready selected :
  credit < protected + maps + semantic + root ->
  appended (step credit protected maps semantic root ready selected) = false.
Proof.
  intro H. unfold step, admission. now rewrite (proj2 (Nat.leb_gt _ _) H).
Qed.

Lemma refused_plan_leaves_predecessor credit protected maps semantic root old next selected :
  visible (step credit protected maps semantic root false selected) old next = old.
Proof. unfold step. destruct (admission credit protected maps semantic root); reflexivity. Qed.

Lemma prepared_plan_leaves_predecessor credit protected maps semantic root old next ready :
  visible (step credit protected maps semantic root ready false) old next = old.
Proof. unfold step. destruct (admission credit protected maps semantic root && ready); reflexivity. Qed.

Lemma admitted_footprint_leaves_protected_bytes credit protected maps semantic root :
  admission credit protected maps semantic root = true ->
  protected <= credit - (maps + semantic + root).
Proof. unfold admission. intro H. apply Nat.leb_le in H. lia. Qed.

Print Assumptions retained_prefix_exact.
Print Assumptions regrown_suffix_is_zero.
Print Assumptions unfunded_resize_does_not_append.
Print Assumptions refused_plan_leaves_predecessor.
Print Assumptions prepared_plan_leaves_predecessor.
Print Assumptions admitted_footprint_leaves_protected_bytes.

(* A succession of catalog edits cannot spend a pending writer's credit.
   Rejections keep the prior generation and do not advance the append tail.
   This models known space refusals, not I/O or a concurrent owner. *)
Definition catalog_edit (protected cost : nat) (state : nat * nat) :=
  let '(credit, catalog) := state in
  match step credit protected 0 0 cost true true with
  | Selected => (credit - cost, S catalog)
  | _ => state
  end.

Lemma unfunded_catalog_edit_leaves_credit_and_catalog protected cost credit catalog :
  credit < protected + cost ->
  catalog_edit protected cost (credit, catalog) = (credit, catalog).
Proof.
  intro H. unfold catalog_edit, step, admission.
  replace (protected + 0 + 0 + cost) with (protected + cost) by lia.
  now rewrite (proj2 (Nat.leb_gt _ _) H).
Qed.

Lemma catalog_edits_preserve_pending_claim protected costs state :
  protected <= fst state ->
  protected <= fst (fold_left (fun current cost => catalog_edit protected cost current) costs state).
Proof.
  revert state. induction costs as [|cost costs IH]; intros [credit catalog] funded; simpl in *.
  - exact funded.
  - apply IH. unfold catalog_edit, step, admission.
    destruct (protected + 0 + 0 + cost <=? credit) eqn:H; simpl; [|exact funded].
    now apply Nat.leb_le in H; lia.
Qed.

Print Assumptions unfunded_catalog_edit_leaves_credit_and_catalog.
Print Assumptions catalog_edits_preserve_pending_claim.

(* Initial filesystem metadata is unreachable until the typed root is
   selected by the Pool checkpoint. Price all three before appending any.
   These costs include physical framing; the allocator and the ordered
   selector must establish that correspondence on the real carrier. *)
Lemma refused_initial_filesystem_leaves_tail_and_name
    credit protected metadata semantic root old new selected :
  credit < protected + metadata + semantic + root ->
  let create := step credit protected metadata semantic root true selected in
  appended create = false /\ visible create old new = old.
Proof.
  intro H. simpl. unfold step, admission.
  now rewrite (proj2 (Nat.leb_gt _ _) H).
Qed.

Lemma initial_metadata_not_visible_before_checkpoint
    credit protected metadata semantic root old new :
  visible (step credit protected metadata semantic root true false) old new = old.
Proof. apply prepared_plan_leaves_predecessor. Qed.

Print Assumptions refused_initial_filesystem_leaves_tail_and_name.
Print Assumptions initial_metadata_not_visible_before_checkpoint.

(* The source may have needed its own earlier durability barrier. Here it is
   already selected and quiescent. The new name, its typed root, the successor
   transaction and any new reclaim-queue pages are one administrative plan.
   The Pool must quote all records including receipt and selector effects;
   the filesystem may not publish a mutable queue or run maintenance first.
   Before selection, immutable staged objects, including nominations, are
   unreachable. This models known space refusals, not failure of device I/O. *)
Definition mounted_snapshot credit protected transaction queue typed selector :=
  step credit protected (transaction + queue) typed selector true.

Lemma unfunded_mounted_snapshot_leaves_tail_and_name
    credit protected transaction queue typed selector old new selected :
  credit < protected + transaction + queue + typed + selector ->
  let create := mounted_snapshot credit protected transaction queue typed selector selected in
  appended create = false /\ visible create old new = old.
Proof.
  intro H. simpl. unfold mounted_snapshot, step, admission.
  replace (protected + (transaction + queue) + typed + selector)
    with (protected + transaction + queue + typed + selector) by lia.
  now rewrite (proj2 (Nat.leb_gt _ _) H).
Qed.

Lemma prepared_mounted_snapshot_preserves_selected_name
    credit protected transaction queue typed selector old new :
  visible (mounted_snapshot credit protected transaction queue typed selector false) old new = old.
Proof. apply prepared_plan_leaves_predecessor. Qed.

Lemma mounted_snapshot_leaves_held_payload_credit
    credit protected transaction queue typed selector :
  mounted_snapshot credit protected transaction queue typed selector true = Selected ->
  protected <= credit - (transaction + queue + typed + selector).
Proof.
  unfold mounted_snapshot, step.
  destruct (admission credit protected (transaction + queue) typed selector) eqn:H;
    [intros _; now apply admitted_footprint_leaves_protected_bytes in H| discriminate].
Qed.

Print Assumptions unfunded_mounted_snapshot_leaves_tail_and_name.
Print Assumptions prepared_mounted_snapshot_preserves_selected_name.
Print Assumptions mounted_snapshot_leaves_held_payload_credit.

(* A complete raw mirror places the pending logical write on both members.
   Each has its own post-reserve credit and exact administrative append cost.
   Summing the free tails would allow one member to spend the other's copy.
   Selector ordering and errors on a member that starts I/O remain external. *)
Definition mirror_admission protected credit_a cost_a credit_b cost_b : bool :=
  (protected + cost_a <=? credit_a) && (protected + cost_b <=? credit_b).

Definition mirrored_snapshot protected credit_a cost_a credit_b cost_b (selected : bool) :=
  if mirror_admission protected credit_a cost_a credit_b cost_b
  then if selected then Selected else Prepared
  else Refused.

Lemma unfunded_mirror_member_leaves_both_tails_and_name
    protected credit_a cost_a credit_b cost_b old new selected :
  credit_a < protected + cost_a \/ credit_b < protected + cost_b ->
  let create := mirrored_snapshot protected credit_a cost_a credit_b cost_b selected in
  appended create = false /\ visible create old new = old.
Proof.
  intro H. simpl. unfold mirrored_snapshot, mirror_admission.
  destruct H as [H|H]; rewrite (proj2 (Nat.leb_gt _ _) H).
  - split; reflexivity.
  - now rewrite andb_false_r.
Qed.

Lemma mirrored_snapshot_leaves_both_held_copies
    protected credit_a cost_a credit_b cost_b :
  mirrored_snapshot protected credit_a cost_a credit_b cost_b true = Selected ->
  protected <= credit_a - cost_a /\ protected <= credit_b - cost_b.
Proof.
  unfold mirrored_snapshot. destruct (mirror_admission _ _ _ _ _) eqn:H;
    [intros _|discriminate].
  unfold mirror_admission in H. apply andb_true_iff in H as [Ha Hb].
  apply Nat.leb_le in Ha. apply Nat.leb_le in Hb. lia.
Qed.

Lemma prepared_mirrored_snapshot_does_not_select
    protected credit_a cost_a credit_b cost_b old new :
  visible (mirrored_snapshot protected credit_a cost_a credit_b cost_b false) old new = old.
Proof. unfold mirrored_snapshot. now destruct (mirror_admission _ _ _ _ _). Qed.

Print Assumptions unfunded_mirror_member_leaves_both_tails_and_name.
Print Assumptions mirrored_snapshot_leaves_both_held_copies.
Print Assumptions prepared_mirrored_snapshot_does_not_select.

(* The release uses the same canonical selector as resize. Its only optional
   dependency is the immutable reclaim plan. Before selection a prepared plan
   confers no authority to delete. Post-selection handoff is best effort; the
   release keeps its selected cursor while transient payload claims are live.
   The Pool must quote exact plan, root and receipt appends on each member. *)
Definition release_reclaim_now (selected : phase) (pending_payload : nat) : bool :=
  match selected with Selected => pending_payload =? 0 | _ => false end.

Lemma unselected_release_starts_no_reclaim (p : phase) pending :
  p <> Selected -> release_reclaim_now p pending = false.
Proof. destruct p; cbn; congruence. Qed.

Lemma selected_release_defers_reclaim_with_live_credit pending :
  0 < pending -> release_reclaim_now Selected pending = false.
Proof. destruct pending; cbn; lia. Qed.

Lemma selected_release_allows_reclaim_without_live_credit :
  release_reclaim_now Selected 0 = true.
Proof. reflexivity. Qed.

Print Assumptions unselected_release_starts_no_reclaim.
Print Assumptions selected_release_defers_reclaim_with_live_credit.
Print Assumptions selected_release_allows_reclaim_without_live_credit.

(* One coupled singleton turn quotes both retirement and root selection.
   A refusal must keep the same cursor and cannot retry unpriced deletion. *)
Definition priced_release_turn (credit held retirement root cursor advance : nat) : nat * nat :=
  if held + retirement + root <=? credit
  then (credit - retirement - root, cursor + advance)
  else (credit, cursor).

Lemma release_at_held_floor_stays_pending held retirement root cursor advance :
  0 < retirement + root ->
  priced_release_turn held held retirement root cursor advance = (held, cursor).
Proof.
  intro positive. unfold priced_release_turn.
  assert ((held + retirement + root <=? held) = false) as blocked by (apply Nat.leb_gt; lia).
  now rewrite blocked.
Qed.

Lemma priced_release_preserves_held_credit credit held retirement root cursor advance :
  held <= credit -> held <= fst (priced_release_turn credit held retirement root cursor advance).
Proof.
  intro funded. unfold priced_release_turn.
  destruct (held + retirement + root <=? credit) eqn:fit; cbn; [apply Nat.leb_le in fit|]; lia.
Qed.

Print Assumptions release_at_held_floor_stays_pending.
Print Assumptions priced_release_preserves_held_credit.

(* A verified sparse map presents the highest mapped block, independently of
   its payload. The removed interval is a hole iff that block is below the
   new end. Retained snapshots have their own immutable maps and geometry. *)
Definition shrink_ready (limit : nat) (highest : option nat) : bool :=
  match highest with Some block => block <? limit | None => true end.

Lemma protected_tail_cannot_append credit protected maps semantic root limit block selected :
  limit <= block ->
  appended (step credit protected maps semantic root (shrink_ready limit (Some block)) selected) = false.
Proof.
  intro H. unfold shrink_ready. rewrite (proj2 (Nat.ltb_ge _ _) H).
  unfold step. destruct (admission credit protected maps semantic root); reflexivity.
Qed.

Lemma protected_tail_keeps_predecessor credit protected maps semantic root limit block old next selected :
  limit <= block ->
  visible (step credit protected maps semantic root (shrink_ready limit (Some block)) selected) old next = old.
Proof.
  intro H. unfold shrink_ready. rewrite (proj2 (Nat.ltb_ge _ _) H).
  apply refused_plan_leaves_predecessor.
Qed.

Lemma admitted_shrink_keeps_all_mappings limit highest block :
  block <= highest -> shrink_ready limit (Some highest) = true -> block < limit.
Proof. simpl. intros H S. apply Nat.ltb_lt in S. lia. Qed.

Print Assumptions protected_tail_cannot_append.
Print Assumptions protected_tail_keeps_predecessor.
Print Assumptions admitted_shrink_keeps_all_mappings.

(* Offline target admission precedes writable open and label activation.
   A selected catalog and its corresponding root are inspected under the
   same claim on the same roster that would serve the writable open. *)
Inductive resize_target := Missing | OtherKind | InvalidVolumeRoot | SelectedVolume.

Definition offline_resize_writer (claimed exact_exported_roster : bool) target : bool :=
  match target with
  | SelectedVolume => claimed && exact_exported_roster
  | _ => false
  end.

Lemma offline_resize_requires_claimed_volume claim roster target :
  offline_resize_writer claim roster target = true <->
  claim = true /\ roster = true /\ target = SelectedVolume.
Proof. destruct target, claim, roster; simpl; intuition discriminate. Qed.

Lemma offline_invalid_target_leaves_labels_and_root claim roster target (labels capacity : nat) :
  target <> SelectedVolume ->
  (if offline_resize_writer claim roster target then None else Some (labels, capacity)) =
  Some (labels, capacity).
Proof. intros H. destruct target; simpl; try reflexivity. contradiction. Qed.

Definition offline_resize_activate claim roster target (probed recovered : nat) :=
  offline_resize_writer claim roster target && (probed =? recovered).

Lemma offline_resize_activation_keeps_target_identity claim roster target probed recovered :
  offline_resize_activate claim roster target probed recovered = true -> probed = recovered.
Proof. unfold offline_resize_activate. now rewrite andb_true_iff, Nat.eqb_eq; intros []. Qed.

Print Assumptions offline_resize_requires_claimed_volume.
Print Assumptions offline_invalid_target_leaves_labels_and_root.
Print Assumptions offline_resize_activation_keeps_target_identity.

Definition offline_shrink_writer claim roster target limit highest :=
  offline_resize_writer claim roster target && shrink_ready limit highest.

Lemma mapped_tail_refuses_offline_writer claim roster target limit block :
  limit <= block -> offline_shrink_writer claim roster target limit (Some block) = false.
Proof.
  intro H. unfold offline_shrink_writer, shrink_ready.
  rewrite (proj2 (Nat.ltb_ge _ _) H). apply andb_false_r.
Qed.

Lemma offline_shrink_requires_safe_recovered_tail claim roster target limit inspected recovered :
  offline_shrink_writer claim roster target limit inspected && shrink_ready limit recovered = true ->
  shrink_ready limit inspected = true /\ shrink_ready limit recovered = true.
Proof.
  unfold offline_shrink_writer. repeat rewrite andb_true_iff. intuition.
Qed.

Print Assumptions mapped_tail_refuses_offline_writer.
Print Assumptions offline_shrink_requires_safe_recovered_tail.

(* Once the volume is published and the Pool cleanly exported, a delivery
   failure must not turn its selected geometry into an unknown outcome. *)
Definition deliver_offline_resize_receipt
    (capacity generation resize_generation : nat) (written flushed : bool) :=
  if andb written flushed then (true, None)
  else (false, Some (capacity, generation, resize_generation)).

Theorem failed_offline_resize_receipt_keeps_selected_geometry
    (capacity generation resize_generation : nat) written flushed :
  written = false \/ flushed = false ->
  deliver_offline_resize_receipt capacity generation resize_generation written flushed =
    (false, Some (capacity, generation, resize_generation)).
Proof. destruct written, flushed; simpl; intuition discriminate. Qed.

Print Assumptions failed_offline_resize_receipt_keeps_selected_geometry.

(* A refusal has no resize receipt. If JSON delivery fails, the same
   reason is available on stderr, without changing the refusal status. *)
Definition deliver_resize_refusal {Reason : Type} (reason : Reason)
    (written flushed : bool) :=
  (false, if andb written flushed then None else Some reason).

Theorem failed_resize_refusal_preserves_reason
    {Reason : Type} (reason : Reason) written flushed :
  written = false \/ flushed = false ->
  deliver_resize_refusal reason written flushed = (false, Some reason).
Proof. destruct written, flushed; simpl; intuition discriminate. Qed.

Print Assumptions failed_resize_refusal_preserves_reason.

(* A live singleton or complete raw mirror may use bounded named retirement
   between validating the request and trying its normal publication. The
   checkpoint preserves the selected logical root, even if it changes its
   physical inventory; that is the obligation of PoolCheckpointRetention.
   Resize and volume snapshot creation plan against the selected root again
   under the same owner. A failed turn cannot append their root. *)
Definition mounted_named_admission_retirement_due valid eligible quiescent :=
  valid && eligible && quiescent.

Definition mounted_named_after_retirement valid eligible quiescent settled :=
  valid && (negb (mounted_named_admission_retirement_due valid eligible quiescent) || settled).

Theorem invalid_resize_never_attempts_retirement eligible quiescent :
  mounted_named_admission_retirement_due false eligible quiescent = false.
Proof. reflexivity. Qed.

Theorem mounted_retirement_needs_eligible_quiescent_owner valid eligible quiescent :
  mounted_named_admission_retirement_due valid eligible quiescent = true ->
  valid = true /\ eligible = true /\ quiescent = true.
Proof. unfold mounted_named_admission_retirement_due. repeat rewrite andb_true_iff. intuition. Qed.

Theorem failed_mounted_retirement_does_not_append_named_root
    valid eligible quiescent credit protected maps semantic root revalidated selected :
  mounted_named_admission_retirement_due valid eligible quiescent = true ->
  appended (step credit protected maps semantic root
    (mounted_named_after_retirement valid eligible quiescent false && revalidated) selected) = false.
Proof.
  intro H. unfold step, mounted_named_after_retirement. rewrite H.
  destruct valid, revalidated; cbn; now rewrite ?andb_false_r.
Qed.

Print Assumptions invalid_resize_never_attempts_retirement.
Print Assumptions mounted_retirement_needs_eligible_quiescent_owner.
Print Assumptions failed_mounted_retirement_does_not_append_named_root.

(* Skipping maintenance with a held claim leaves ordinary admission in
   charge. The maintenance test never overrides the protected-byte test. *)
Theorem named_retirement_never_spends_protected_credit
    valid eligible quiescent settled credit protected maps semantic root revalidated selected :
  credit < protected + maps + semantic + root ->
  appended (step credit protected maps semantic root
    (mounted_named_after_retirement valid eligible quiescent settled && revalidated) selected) = false.
Proof. apply unfunded_resize_does_not_append.
Qed.

Print Assumptions named_retirement_never_spends_protected_credit.

(* An admin turn is narrower than a pressure hint. Mirror eligibility is
   the settled complete-roster birth check; both member plans and verified
   selection are still properties of the allocator, not of this predicate. *)
Definition mounted_admin_history_due
    publishable no_claims no_grants singleton_due mirror_due :=
  publishable && no_claims && no_grants && (singleton_due || mirror_due).

Lemma mounted_admin_mirror_requires_unheld_writer publishable no_claims no_grants due :
  mounted_admin_history_due publishable no_claims no_grants false due = true ->
  publishable = true /\ no_claims = true /\ no_grants = true /\ due = true.
Proof. unfold mounted_admin_history_due. cbn. repeat rewrite andb_true_iff. intuition. Qed.

Lemma mounted_admin_preserves_singleton_gate publishable no_claims no_grants due :
  mounted_admin_history_due publishable no_claims no_grants due false =
  (publishable && no_claims && no_grants && due).
Proof. unfold mounted_admin_history_due. now rewrite orb_false_r. Qed.

Print Assumptions mounted_admin_mirror_requires_unheld_writer.
Print Assumptions mounted_admin_preserves_singleton_gate.

(* The exported complete-roster owner can reuse the same bounded standalone
   retirement turn only after labels are active and the operation checks
   its recovered target against the read-only admission. For snapshot
   create, this is the source DatasetId, not its selected root generation.
   A failed turn returns no resize or snapshot acknowledgement. *)
Definition offline_named_retirement_due
    claim roster target probed recovered request_valid history_due :=
  offline_resize_activate claim roster target probed recovered
    && request_valid && history_due.

Definition offline_named_after_retirement
    claim roster target probed recovered request_valid history_due settled :=
  offline_resize_activate claim roster target probed recovered
    && request_valid
    && (negb (offline_named_retirement_due claim roster target probed recovered
      request_valid history_due) || settled).

Theorem invalid_offline_named_request_never_attempts_retirement
    claim roster target probed recovered history_due :
  offline_named_retirement_due claim roster target probed recovered false history_due = false.
Proof.
  unfold offline_named_retirement_due. destruct (offline_resize_activate claim roster target probed recovered); reflexivity.
Qed.

Theorem offline_named_retirement_requires_recovered_identity
    claim roster target probed recovered request_valid history_due :
  offline_named_retirement_due claim roster target probed recovered request_valid history_due = true ->
  probed = recovered.
Proof.
  unfold offline_named_retirement_due. repeat rewrite andb_true_iff. intros [[H _] _].
  now apply offline_resize_activation_keeps_target_identity in H.
Qed.

Theorem failed_offline_named_retirement_does_not_append_root
    claim roster target probed recovered request_valid history_due
    credit protected maps semantic root revalidated selected :
  offline_named_retirement_due claim roster target probed recovered request_valid history_due = true ->
  appended (step credit protected maps semantic root
    (offline_named_after_retirement claim roster target probed recovered
      request_valid history_due false && revalidated) selected) = false.
Proof.
  intro H. unfold step, offline_named_after_retirement. rewrite H.
  destruct (offline_resize_activate claim roster target probed recovered), request_valid, revalidated;
    cbn; now rewrite ?andb_false_r.
Qed.

Definition offline_named_recovery_due births :=
  (1024 <? births) && (births <=? 16384).

Theorem offline_named_recovery_is_bounded births :
  offline_named_recovery_due births = true -> births <= 16384.
Proof. unfold offline_named_recovery_due. rewrite andb_true_iff, Nat.leb_le. intuition. Qed.

Theorem offline_named_recovery_refuses_above_bound births :
  16384 < births -> offline_named_recovery_due births = false.
Proof.
  intro H. unfold offline_named_recovery_due.
  apply Nat.leb_gt in H. now rewrite H, andb_false_r.
Qed.

(* The exclusive mirror reuses the bounded scan only with both members.
   Recovered identity and request validity remain the CLI's earlier gate. *)
Definition offline_mirror_recovery_due complete births :=
  complete && offline_named_recovery_due births.

Theorem offline_mirror_recovery_requires_complete_bounded_history complete births :
  offline_mirror_recovery_due complete births = true ->
  complete = true /\ 1024 < births /\ births <= 16384.
Proof.
  unfold offline_mirror_recovery_due, offline_named_recovery_due.
  rewrite !andb_true_iff, Nat.ltb_lt, Nat.leb_le. intuition.
Qed.

Theorem offline_mirror_recovery_cannot_nominate_from_a_partial_roster births :
  offline_mirror_recovery_due false births = false.
Proof. reflexivity. Qed.

Print Assumptions offline_mirror_recovery_requires_complete_bounded_history.
Print Assumptions offline_mirror_recovery_cannot_nominate_from_a_partial_roster.

Print Assumptions offline_named_recovery_is_bounded.
Print Assumptions offline_named_recovery_refuses_above_bound.

Print Assumptions invalid_offline_named_request_never_attempts_retirement.
Print Assumptions offline_named_retirement_requires_recovered_identity.
Print Assumptions failed_offline_named_retirement_does_not_append_root.

(* Exported creation admits a vacant name and the exact filesystem parent.
   None denotes a valid pool-root child without a cataloged parent. The
   caller still owns the fixed roster, and checks geometry and properties. *)
Definition same_create_parent (inspected recovered : option nat) :=
  match inspected, recovered with
  | None, None => true
  | Some p, Some q => p =? q
  | _, _ => false
  end.

Definition may_retire_for_create claim due valid vacant inspected recovered :=
  claim && due && valid && vacant && same_create_parent inspected recovered.

Theorem create_retirement_preserves_admission claim due valid vacant inspected recovered :
  may_retire_for_create claim due valid vacant inspected recovered = true ->
  claim = true /\ due = true /\ valid = true /\ vacant = true /\ inspected = recovered.
Proof.
  unfold may_retire_for_create. repeat rewrite andb_true_iff.
  intros [[[[Hc Hd] Hv] Hn] Hp]. repeat split; try assumption.
  destruct inspected, recovered; simpl in Hp; try discriminate; auto.
  now apply Nat.eqb_eq in Hp; subst.
Qed.

(* A selecting edit uses the post-turn Pool generation. Neither preparation
   nor a failed turn can expose a name or sparse root. The root is empty at
   the requested geometry; the model assumes the existing publisher selects
   both fields together and enforces the credit test in [step]. *)
Definition create_volume_selection credit protected semantic root (capacity : nat)
    generation old (vacant same_parent valid settled selected : bool) :=
  let phase := step credit protected 0 semantic root
    (vacant && same_parent && valid && settled) selected in
  match phase with
  | Selected => Some (S generation, capacity, None : option nat)
  | _ => old
  end.

Theorem failed_create_turn_keeps_catalog_and_typed_root
    credit protected semantic root capacity generation old vacant same_parent valid selected :
  create_volume_selection credit protected semantic root (capacity : nat)
    generation old vacant same_parent valid false selected = old.
Proof. unfold create_volume_selection, step. now rewrite andb_false_r, andb_false_r. Qed.

Theorem successful_create_selects_sparse_root_at_current_birth
    credit protected semantic root capacity planned settled old :
  admission credit protected 0 semantic root = true ->
  create_volume_selection credit protected semantic root (capacity : nat)
    (planned + settled) old true true true true true =
  Some (S (planned + settled), capacity, None).
Proof. intro H. unfold create_volume_selection, step. now rewrite H. Qed.

Print Assumptions create_retirement_preserves_admission.
Print Assumptions failed_create_turn_keeps_catalog_and_typed_root.
Print Assumptions successful_create_selects_sparse_root_at_current_birth.

(* The provisional filesystem transaction has no external effect. The
   existing selected roots must verify with the creation key before a
   maintenance turn; the owner then uses the recovered catalog and signs
   the empty transaction for its final Pool birth. The model assumes the
   existing exact credit/selection contract and trusted signature checks. *)
Definition may_retire_for_filesystem claim due valid vacant before_key recovered_key
    inspected recovered :=
  may_retire_for_create claim due valid vacant inspected recovered && before_key && recovered_key.

Theorem unverified_create_key_cannot_retire claim due valid vacant before_key recovered_key
    inspected recovered :
  before_key = false \/ recovered_key = false ->
  may_retire_for_filesystem claim due valid vacant before_key recovered_key inspected recovered = false.
Proof.
  intros [-> | ->]; unfold may_retire_for_filesystem;
    now rewrite !andb_false_r.
Qed.

Definition select_named_filesystem credit protected metadata semantic root generation
    (signed_birth : nat) (admitted settled selected : bool) (old : option (nat * nat)) :=
  match step credit protected metadata semantic root
          (admitted && settled && (signed_birth =? S generation)) selected with
  | Selected => Some (S generation, signed_birth)
  | _ => old
  end.

Theorem filesystem_create_refuses_provisional_birth
    credit protected metadata semantic root planned turn old admitted selected :
  0 < turn ->
  select_named_filesystem credit protected metadata semantic root (planned + turn)
    (S planned) admitted true selected old = old.
Proof.
  intro H. unfold select_named_filesystem, step.
  assert (Hbirth : (S planned =? S (planned + turn)) = false)
    by (apply Nat.eqb_neq; lia).
  now rewrite Hbirth, !andb_false_r.
Qed.

Theorem initial_filesystem_selection_joins_name_and_signed_birth
    credit protected metadata semantic root generation birth old admitted settled selected :
  select_named_filesystem credit protected metadata semantic root generation birth
    admitted settled selected old <> old ->
  admission credit protected metadata semantic root = true /\
  admitted = true /\ settled = true /\ selected = true /\
  birth = S generation /\
  select_named_filesystem credit protected metadata semantic root generation birth
    admitted settled selected old = Some (S generation, birth).
Proof.
  unfold select_named_filesystem, step.
  destruct (admission credit protected metadata semantic root), admitted, settled,
    selected, (birth =? S generation) eqn:H; cbn; try congruence.
  intros _. apply Nat.eqb_eq in H. repeat split; assumption.
Qed.

Print Assumptions unverified_create_key_cannot_retire.
Print Assumptions filesystem_create_refuses_provisional_birth.
Print Assumptions initial_filesystem_selection_joins_name_and_signed_birth.

(* The old and new names identify one stable dataset and its selected
   dependencies. The parent ID covers the destination, if it is nested.
   An exported history turn changes inventory, not this catalog view.
   The existing catalog publisher must select all affected names together. *)
Definition exact_rename source parent recovered_source recovered_parent :=
  (source =? recovered_source) && same_create_parent parent recovered_parent.

Theorem exact_rename_requires_both_identities source parent recovered_source recovered_parent :
  exact_rename source parent recovered_source recovered_parent = true ->
  source = recovered_source /\ parent = recovered_parent.
Proof.
  unfold exact_rename. rewrite andb_true_iff, Nat.eqb_eq.
  intros [Hs Hp]. split; [exact Hs|].
  destruct parent, recovered_parent; simpl in Hp; try discriminate; auto.
  now apply Nat.eqb_eq in Hp; subst.
Qed.

Definition may_retire_for_rename claim due valid source parent recovered_source recovered_parent :=
  claim && due && valid && exact_rename source parent recovered_source recovered_parent.

Theorem rename_retirement_requires_claim_and_exact_plan
    claim due valid source parent recovered_source recovered_parent :
  may_retire_for_rename claim due valid source parent recovered_source recovered_parent = true ->
  claim = true /\ due = true /\ valid = true /\
  source = recovered_source /\ parent = recovered_parent.
Proof.
  unfold may_retire_for_rename. repeat rewrite andb_true_iff.
  intros [[[Hc Hd] Hv] Hr]. now apply exact_rename_requires_both_identities in Hr.
Qed.

(* Each view holds the same stable volume ID, typed root, and dependent
   snapshot IDs. The two names here stand for the full atomic catalog view.
   A failed or interrupted turn cannot expose the successor view. *)
Definition select_rename credit protected root validated settled selected
    source parent recovered_source recovered_parent old_name new_name (payload : nat) :=
  let phase := step credit protected 0 0 root
     (validated && settled && exact_rename source parent recovered_source recovered_parent)
     selected in
  (visible phase old_name new_name, source, payload).

Theorem rename_before_selection_keeps_old_view
    credit protected root valid settled source parent recovered_source recovered_parent old_name new_name payload :
  select_rename credit protected root valid settled false source parent recovered_source recovered_parent
     old_name new_name payload = (old_name, source, payload).
Proof. unfold select_rename. now rewrite prepared_plan_leaves_predecessor. Qed.

Theorem rename_selected_keeps_stable_identity_and_dependencies
    credit protected root source parent old_name new_name payload :
  admission credit protected 0 0 root = true ->
  select_rename credit protected root true true true source parent source parent
     old_name new_name payload = (new_name, source, payload).
Proof.
  intro H. unfold select_rename, exact_rename, step. rewrite H, Nat.eqb_refl.
  destruct parent; cbn; now try rewrite Nat.eqb_refl.
Qed.

Print Assumptions exact_rename_requires_both_identities.
Print Assumptions rename_retirement_requires_claim_and_exact_plan.
Print Assumptions rename_before_selection_keeps_old_view.
Print Assumptions rename_selected_keeps_stable_identity_and_dependencies.

(* The serving owner uses the same catalog admission before and after a
   bounded history turn. A complete mirror and quiescence permit the turn,
   not a new rename authority or extra writer credit. *)
Definition may_retire_for_mounted_rename mirror quiet due valid
    source parent admitted_source admitted_parent :=
  mirror && quiet &&
  may_retire_for_rename true due valid source parent admitted_source admitted_parent.

Theorem mounted_rename_history_requires_quiescence_and_exact_plan
    mirror quiet due valid source parent admitted_source admitted_parent :
  may_retire_for_mounted_rename mirror quiet due valid
    source parent admitted_source admitted_parent = true ->
  mirror = true /\ quiet = true /\ due = true /\ valid = true /\
  source = admitted_source /\ parent = admitted_parent.
Proof.
  unfold may_retire_for_mounted_rename. repeat rewrite andb_true_iff.
  intros [[Mirror Quiet] Plan].
  apply rename_retirement_requires_claim_and_exact_plan in Plan. intuition.
Qed.

Theorem mounted_rename_rechecks_admission_after_history
    credit protected root validated settled selected source parent observed_source observed_parent
    old_name new_name payload :
  (settled = false \/ source <> observed_source \/ parent <> observed_parent) ->
  select_rename credit protected root validated settled selected
    source parent observed_source observed_parent old_name new_name payload =
  (old_name, source, payload).
Proof.
  intros Conflict. unfold select_rename.
  destruct (validated && settled && exact_rename source parent observed_source observed_parent)
    eqn:Checked.
  - repeat rewrite andb_true_iff in Checked.
    destruct Checked as [[_ Settled] Exact].
    apply exact_rename_requires_both_identities in Exact. intuition congruence.
  - unfold step. destruct (admission credit protected 0 0 root); reflexivity.
Qed.

Print Assumptions mounted_rename_history_requires_quiescence_and_exact_plan.
Print Assumptions mounted_rename_rechecks_admission_after_history.
