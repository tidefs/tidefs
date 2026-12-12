(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith List Bool Lia.
Import ListNotations.

Section Recovery.
Context {Payload : Type}.
(* One admitted member and a current, independently verified receipt.
   A match represents both exact length and digest. Locations passed to the
   search are integrity-checked and in decreasing physical sequence order.
   The append-only member must retain the selected predecessor until another
   receipt is durable. Import and a later checkpoint's rollback capture both
   use this selection when the indexed record fails its payload checksum.
   Receipt convergence and media verification are outside this model. *)
Variable matches : Payload -> Payload -> bool.
Hypothesis exact : forall named stored, matches named stored = true <-> stored = named.

Inductive indexed := Missing | Unreadable | Readable (payload : Payload).

Definition read_checkpoint (named : Payload) (current : indexed)
    (prior : list Payload) : option Payload :=
  match current with
  | Missing => None
  | Unreadable => find (matches named) prior
  | Readable latest => if matches named latest then Some latest else find (matches named) prior
  end.

Theorem only_receipted_bytes named current prior result :
  read_checkpoint named current prior = Some result -> result = named.
Proof.
  destruct current as [| |latest]; cbn; try discriminate.
  - intro R. apply find_some in R as [_ M]. now apply exact.
  - destruct (matches named latest) eqn:M.
    + intros [= <-]. now apply exact.
    + intro R. apply find_some in R as [_ M']. now apply exact.
Qed.

Theorem replacement_payload_without_receipt named latest prior :
  In named prior -> read_checkpoint named (Readable latest) prior = Some named.
Proof.
  intros Retained. destruct (read_checkpoint named (Readable latest) prior) eqn:R.
  - now apply only_receipted_bytes in R as ->.
  - simpl in R. destruct (matches named latest); try discriminate.
    apply (find_none _ _ R) in Retained.
    assert (matches named named = true) by (apply exact; reflexivity).
    congruence.
Qed.

Theorem unreadable_replacement_uses_receipted_predecessor named prior :
  In named prior -> read_checkpoint named Unreadable prior = Some named.
Proof.
  intros Retained. simpl. destruct (find (matches named) prior) eqn:R.
  - apply find_some in R as [_ M]. now apply exact in M as ->.
  - apply (find_none _ _ R) in Retained.
    assert (matches named named = true) by (apply exact; reflexivity).
    congruence.
Qed.

Theorem replacement_receipt_selects_successor predecessor successor :
  read_checkpoint successor (Readable successor) [predecessor] = Some successor.
Proof.
  assert (matches successor successor = true) by (apply exact; reflexivity).
  simpl. now rewrite H.
Qed.
(* A two-member publisher can replace either indexed payload before its
   common old receipt changes. A retained old version on each member
   suffices; the new payloads need not agree or occur at the same offset. *)
Theorem mirrored_prepare_keeps_named_checkpoint named a b prior_a prior_b :
  In named prior_a -> In named prior_b ->
  (read_checkpoint named (Readable a) prior_a,
   read_checkpoint named (Readable b) prior_b) = (Some named, Some named).
Proof.
  intros A B. rewrite (replacement_payload_without_receipt named a prior_a A),
    (replacement_payload_without_receipt named b prior_b B). reflexivity.
Qed.
End Recovery.

(* Clean volume sync already verified the live selector and the receipt.
   When a newer unselected append hides the old root, history is indexed by
   birth, not physical adjacency. A frame mismatch supplies no payload. *)
Section CleanHiddenRoot.
Context {Payload : Type}.
Variable verifies : Payload -> bool.
Variable lookup : nat -> option Payload.
Variable retired : nat -> bool.
Definition clean_hidden_root receipt latest :=
  match receipt with
  | S birth =>
      if (receipt <? latest) && negb (retired birth) then
        match lookup birth with
        | Some data => if verifies data then Some data else None
        | None => None
        end
      else None
  | 0 => None
  end.

Theorem hidden_root_uses_only_exact_live_birth birth latest data :
  clean_hidden_root (S birth) latest = Some data ->
  S birth < latest /\ retired birth = false /\
  lookup birth = Some data /\ verifies data = true.
Proof.
  unfold clean_hidden_root.
  destruct (S birth <? latest) eqn:N; cbn [andb]; try discriminate.
  destruct (retired birth) eqn:R; simpl; try discriminate.
  destruct (lookup birth) as [old|] eqn:L; try discriminate.
  destruct (verifies old) eqn:V; try discriminate.
  intros [= <-]. apply Nat.ltb_lt in N. auto.
Qed.

Theorem verified_relocated_birth_suffices birth latest data :
  S birth < latest -> retired birth = false ->
  lookup birth = Some data -> verifies data = true ->
  clean_hidden_root (S birth) latest = Some data.
Proof.
  intros N R L V. apply Nat.ltb_lt in N.
  unfold clean_hidden_root. now rewrite N, R, L, V.
Qed.

Theorem retired_or_bad_hidden_birth_refuses birth latest data :
  lookup birth = Some data ->
  retired birth = true \/ verifies data = false ->
  clean_hidden_root (S birth) latest = None.
Proof.
  intros L Bad. destruct (clean_hidden_root (S birth) latest) as [out|] eqn:C; auto.
  apply hidden_root_uses_only_exact_live_birth in C. destruct C as [_ [R [L' V]]].
  assert (out = data) by congruence. subst out. destruct Bad; congruence.
Qed.
End CleanHiddenRoot.

Print Assumptions hidden_root_uses_only_exact_live_birth.
Print Assumptions verified_relocated_birth_suffices.
Print Assumptions retired_or_bad_hidden_birth_refuses.


(* The single-member publisher owns a receipt transition, not a second store
   transaction. PayloadExact means that the append's barrier completed and
   an integrity-checked read returned exactly the requested bytes. The old
   receipt and its exact lifetime remain eligible until a successor receipt
   can be selected. Assume the carrier implements these barriers and record
   verification; no filesystem or device effects are proved here. *)
Inductive checkpoint_step :=
| PayloadPending | PayloadRejected | PayloadExact
| ReceiptUncertain | ReceiptExact | FinalBarrier.

Definition may_append_receipt step :=
  match step with PayloadExact => true | _ => false end.

Definition recovery_candidates step (previous successor : nat) :=
  match step with
  | PayloadPending | PayloadRejected | PayloadExact => [previous]
  | ReceiptUncertain => [previous; successor]
  | ReceiptExact | FinalBarrier => [successor]
  end.

Definition may_acknowledge step :=
  match step with FinalBarrier => true | _ => false end.

Theorem no_receipt_without_exact_payload step :
  may_append_receipt step = true -> step = PayloadExact.
Proof. now destruct step. Qed.

Theorem rejected_payload_preserves_predecessor previous successor :
  recovery_candidates PayloadRejected previous successor = [previous] /\
  may_append_receipt PayloadRejected = false.
Proof. auto. Qed.

Theorem no_acknowledgement_on_uncertain_receipt previous successor :
  recovery_candidates ReceiptUncertain previous successor = [previous; successor] /\
  may_acknowledge ReceiptUncertain = false.
Proof. auto. Qed.

Theorem acknowledgement_requires_final_barrier step previous successor :
  may_acknowledge step = true ->
  step = FinalBarrier /\ recovery_candidates step previous successor = [successor].
Proof. now destruct step. Qed.

(* Reuse the dependency batch's completed barrier only for the same direct
   member, at the same record frontier, with no pending work belonging to
   the wider Pool barrier. Reusing previously published objects does not by
   itself produce such evidence. This witness cannot satisfy the later
   checkpoint payload, receipt or final acknowledgement barriers. *)
Inductive dependency_barrier := NoBatchBarrier | SyncedBatch (frontier : nat).

Definition may_reuse_dependency_barrier (direct_member : bool)
    (pending_pool_work : bool) (current : nat) (batch : dependency_barrier) :=
  match batch with
  | NoBatchBarrier => false
  | SyncedBatch observed => direct_member && negb pending_pool_work && Nat.eqb observed current
  end.

Theorem reuse_requires_exact_batch_frontier direct pending current batch :
  may_reuse_dependency_barrier direct pending current batch = true ->
  direct = true /\ pending = false /\ batch = SyncedBatch current.
Proof.
  destruct batch as [|observed], direct, pending; simpl; try discriminate.
  now intros H%Nat.eqb_eq; subst.
Qed.

Theorem exact_quiet_batch_satisfies_dependency_cut current :
  may_reuse_dependency_barrier true false current (SyncedBatch current) = true.
Proof. simpl. apply Nat.eqb_refl. Qed.

Theorem dependency_barrier_cannot_acknowledge_checkpoint direct pending current batch :
  may_reuse_dependency_barrier direct pending current batch = true ->
  may_acknowledge PayloadPending = false.
Proof. reflexivity. Qed.

(* The successful synchronous append establishes a durable record at the
   exact frontier. The ordinary strict barrier additionally handles pending
   reclaim state, the raw selector and sidecars. Reuse discharges just the
   receipt's media flush when those extra effects are not needed. It neither
   authenticates the receipt nor authorizes consumer acknowledgement. *)
Definition reuse_receipt_record_flush direct synchronous quiet frontier_match :=
  direct && synchronous && quiet && frontier_match.

Theorem reuse_requires_durable_exact_frontier direct synchronous quiet frontier_match :
  reuse_receipt_record_flush direct synchronous quiet frontier_match = true ->
  direct = true /\ synchronous = true /\ quiet = true /\ frontier_match = true.
Proof. now destruct direct, synchronous, quiet, frontier_match. Qed.

Theorem pending_strict_work_requires_barrier direct synchronous frontier_match :
  reuse_receipt_record_flush direct synchronous false frontier_match = false.
Proof. now destruct direct, synchronous. Qed.

Theorem reused_receipt_flush_is_not_acknowledgement direct synchronous quiet frontier_match :
  reuse_receipt_record_flush direct synchronous quiet frontier_match = true ->
  may_acknowledge ReceiptUncertain = false /\ may_acknowledge ReceiptExact = false.
Proof. auto. Qed.

(* The record bytes alone do not attest whether its owning flush returned.
   An incomplete selecting write may leave the same durable damaged body
   as a later media error on a receipt for an acknowledged checkpoint. *)
Inductive damaged_receipt_history := InterruptedAppend | DamagedAfterAck.
Inductive receipt_body_observation := DamagedBody.
Inductive receipt_recovery := RecoverPrevious | RefuseDamagedSelection.

Definition observe_damaged_receipt (_ : damaged_receipt_history) := DamagedBody.
Definition required_damaged_recovery history :=
  match history with
  | InterruptedAppend => RecoverPrevious
  | DamagedAfterAck => RefuseDamagedSelection
  end.

Theorem damaged_body_alone_cannot_choose_safe_recovery
    (recover : receipt_body_observation -> receipt_recovery) :
  ~ (forall history, recover (observe_damaged_receipt history) =
                     required_damaged_recovery history).
Proof.
  intro H.
  pose proof (H InterruptedAppend) as before.
  pose proof (H DamagedAfterAck) as after.
  change (recover DamagedBody = RecoverPrevious) in before.
  change (recover DamagedBody = RefuseDamagedSelection) in after.
  rewrite before in after. discriminate after.
Qed.

(* The filesystem's singleton quota and feature-pointer tables have no
   receipt-generation consumer. They may keep the existing publication
   only when strict receipt lookup and a byte comparison establish the
   exact desired value. The lookup and the prior publication's durability
   are carrier obligations; this model does not attest either. *)
Section TablePublication.
Context {Bytes : Type}.
Variable equal : Bytes -> Bytes -> bool.
Hypothesis equality_exact : forall a b, equal a b = true <-> a = b.

Definition may_reuse_table existing wanted :=
  match existing with
  | Some current => equal current wanted
  | None => false
  end.

Theorem reuse_requires_exact_published_table existing wanted :
  may_reuse_table existing wanted = true -> existing = Some wanted.
Proof.
  destruct existing as [current|]; cbn; try discriminate.
  intros H. now apply equality_exact in H as ->.
Qed.

Theorem missing_or_changed_table_requires_publication existing wanted :
  existing <> Some wanted -> may_reuse_table existing wanted = false.
Proof.
  intros Different. destruct (may_reuse_table existing wanted) eqn:Decision; auto.
  exfalso. apply Different. now apply reuse_requires_exact_published_table.
Qed.
(* The mirror path first establishes a complete roster with indexed slots
   at the current topology. The strict read must still verify both copies. *)
Definition may_reuse_mirror_table complete_roster existing wanted :=
  complete_roster && may_reuse_table existing wanted.

Theorem mirror_reuse_requires_complete_and_exact roster existing wanted :
  may_reuse_mirror_table roster existing wanted = true ->
  roster = true /\ existing = Some wanted.
Proof.
  unfold may_reuse_mirror_table. rewrite andb_true_iff. intros [R E].
  split; [exact R | now apply reuse_requires_exact_published_table].
Qed.

End TablePublication.

(* Each observed copy has already been checked against the member identity.
   None is a damaged or unreadable copy, not an empty authenticated choice.
   The writer only starts after the copies agree, writes and verifies the
   exact receipt first, then activates it one disjoint copy at a time. *)
Record receipt_selection := {
  selection_generation : nat;
  exact_receipt_birth : option nat;
}.

Definition select_receipt (a b : option receipt_selection) :=
  match a, b with
  | None, single | single, None => single
  | Some x, Some y =>
      let gx := selection_generation x in
      let gy := selection_generation y in
      if Nat.eqb gx gy then
        match exact_receipt_birth x, exact_receipt_birth y with
        | None, None => Some x
        | Some px, Some py => if Nat.eqb px py then Some x else None
        | _, _ => None
        end
      else if Nat.eqb (S gx) gy then Some y
      else if Nat.eqb (S gy) gx then Some x
      else None
  end.

Inductive selected_read := EmptyCheckpoint | ExactCheckpoint (birth : nat) | RefuseCheckpoint.

Definition read_selected_receipt (verify : nat -> bool) a b :=
  match select_receipt a b with
  | None => RefuseCheckpoint
  | Some choice =>
      match exact_receipt_birth choice with
      | None => EmptyCheckpoint
      | Some birth => if verify birth then ExactCheckpoint birth else RefuseCheckpoint
      end
  end.

Theorem unselected_damage_cannot_hide_exact_predecessor verify generation previous :
  verify previous = true ->
  let old := {| selection_generation := generation; exact_receipt_birth := Some previous |} in
  read_selected_receipt verify (Some old) (Some old) = ExactCheckpoint previous /\
  read_selected_receipt verify None (Some old) = ExactCheckpoint previous.
Proof.
  intro V. cbv beta iota zeta delta [read_selected_receipt select_receipt selection_generation exact_receipt_birth].
  rewrite ?Nat.eqb_refl, ?V. auto.
Qed.

Theorem one_new_copy_never_falls_back_to_old_receipt verify generation previous next :
  verify next = false ->
  let old := {| selection_generation := generation; exact_receipt_birth := Some previous |} in
  let new := {| selection_generation := S generation; exact_receipt_birth := Some next |} in
  read_selected_receipt verify (Some new) (Some old) = RefuseCheckpoint /\
  read_selected_receipt verify (Some old) (Some new) = RefuseCheckpoint.
Proof.
  intro V. cbv beta iota zeta delta [read_selected_receipt select_receipt selection_generation exact_receipt_birth].
  assert (G1 : S generation =? generation = false) by (apply Nat.eqb_neq; lia).
  assert (G2 : generation =? S generation = false) by (apply Nat.eqb_neq; lia).
  assert (G3 : S (S generation) =? generation = false) by (apply Nat.eqb_neq; lia).
  rewrite ?G1, ?G2, ?G3, ?Nat.eqb_refl, ?V. auto.
Qed.

Theorem acknowledged_choice_survives_either_copy_loss verify choice :
  read_selected_receipt verify None (Some choice) =
  read_selected_receipt verify (Some choice) None.
Proof. reflexivity. Qed.

Theorem no_selector_cannot_be_interpreted_as_empty verify :
  read_selected_receipt verify None None = RefuseCheckpoint.
Proof. reflexivity. Qed.

(* Reading an indexed receipt in one bounded window still feeds its
   verified frame to the same selection check. An issued short window is
   a transfer failure, not a reason to try another frame or an old birth.
   These observations assume the positioned read and verifier are sound. *)
Inductive receipt_observation :=
  | IncompleteReceipt | DamagedReceipt | VerifiedReceipt (birth : nat).

Definition verify_observed_receipt expected seen :=
  match seen with
  | VerifiedReceipt observed => Nat.eqb observed expected
  | IncompleteReceipt | DamagedReceipt => false
  end.

Theorem complete_receipt_window_binds_selected_birth expected seen :
  verify_observed_receipt expected seen = true -> seen = VerifiedReceipt expected.
Proof.
  destruct seen; simpl; try discriminate.
  intros H. apply Nat.eqb_eq in H. now subst.
Qed.

Theorem bounded_receipt_failure_never_uses_an_older_birth expected backup :
  let settled := {| selection_generation := 1; exact_receipt_birth := Some expected |} in
  let old := {| selection_generation := 0; exact_receipt_birth := Some backup |} in
  read_selected_receipt (fun birth => verify_observed_receipt birth IncompleteReceipt)
      (Some settled) (Some old) = RefuseCheckpoint /\
  read_selected_receipt (fun birth => verify_observed_receipt birth DamagedReceipt)
      (Some settled) (Some old) = RefuseCheckpoint.
Proof. split; reflexivity. Qed.

Print Assumptions complete_receipt_window_binds_selected_birth.
Print Assumptions bounded_receipt_failure_never_uses_an_older_birth.

(* Inventory addresses are not selection. A stable birth may move to any
   verified address. Staging another birth cannot alter the chosen one. *)
Definition exact_inventory_lookup (digest expected : nat) (at_birth : option nat) :=
  match at_birth with
  | Some address => if Nat.eqb digest expected then Some address else None
  | None => None
  end.

Theorem unselected_inventory_birth_does_not_change_the_selected_address
    selected_birth (address : nat) digest
    (lookup : nat -> option nat) other_birth other_address :
  selected_birth <> other_birth -> lookup selected_birth = Some address ->
  exact_inventory_lookup digest digest
    ((fun birth => if Nat.eqb birth other_birth then Some other_address else lookup birth)
       selected_birth) = Some address.
Proof.
  intros H Located. unfold exact_inventory_lookup.
  apply Nat.eqb_neq in H. rewrite H, Located, Nat.eqb_refl. reflexivity.
Qed.

(* The member emits a link only to its previously selected receipt, not its
   latest append. A complete staged record cannot enter that selected chain.
   Reclamation can forget a prefix; it may never substitute a different link. *)
Definition stage_birth (birth parent : nat) (parents : nat -> option nat) :=
  fun query => if Nat.eqb query birth then Some parent else parents query.

Fixpoint selected_chain (fuel selected : nat) (parents : nat -> option nat) : list nat :=
  match fuel with
  | 0 => nil
  | S remaining =>
      match parents selected with
      | Some parent =>
          if parent <? selected then cons selected (selected_chain remaining parent parents)
          else nil
      | None => nil
      end
  end.

Theorem newer_staged_birth_cannot_change_selection_history fuel selected parents birth parent :
  selected < birth ->
  selected_chain fuel selected (stage_birth birth parent parents) =
  selected_chain fuel selected parents.
Proof.
  revert selected. induction fuel as [|fuel IH]; intros selected Ordered; simpl; auto.
  unfold stage_birth at 1.
  assert (Ne : (selected =? birth) = false) by (apply Nat.eqb_neq; lia).
  rewrite Ne. destruct (parents selected) as [previous|]; auto.
  destruct (previous <? selected) eqn:Step; auto.
  f_equal. apply IH. apply Nat.ltb_lt in Step. lia.
Qed.

Theorem selected_successor_skips_an_intervening_staged_birth
    fuel old staged new parents : old < staged -> staged < new ->
  selected_chain (S fuel) new (stage_birth new old (stage_birth staged old parents)) =
    cons new (selected_chain fuel old parents).
Proof.
  intros Old New. simpl. unfold stage_birth at 1. rewrite Nat.eqb_refl.
  assert (Link : (old <? new) = true) by (apply Nat.ltb_lt; lia). rewrite Link.
  f_equal. rewrite newer_staged_birth_cannot_change_selection_history by lia.
  rewrite newer_staged_birth_cannot_change_selection_history by lia. reflexivity.
Qed.

(* Only the never-activated, authenticated initialization choice allows an
   unpublished catalog. Explicit deletion and unverifiable authority are
   not initialization. Pool admission additionally requires the full roster. *)
Definition virgin_member (choice : option receipt_selection) : bool :=
  match choice with
  | Some {| selection_generation := 0; exact_receipt_birth := None |} => true
  | _ => false
  end.

Definition admit_unpublished (complete : bool) (members : list (option receipt_selection)) :=
  if complete then
    match members with
    | nil => false
    | _ => forallb virgin_member members
    end
  else false.

Theorem unselected_initial_append_is_unpublished staged :
  let genesis := {| selection_generation := 0; exact_receipt_birth := None |} in
  admit_unpublished true (cons (Some genesis) nil) = true /\
  admit_unpublished true (cons (Some {| selection_generation := 1;
                                        exact_receipt_birth := Some staged |}) nil) = false.
Proof. split; reflexivity. Qed.

Theorem deletion_and_missing_copy_are_not_genesis generation others :
  admit_unpublished true (cons (Some {| selection_generation := S generation;
                                       exact_receipt_birth := None |}) others) = false /\
  admit_unpublished true (cons None others) = false /\
  admit_unpublished false others = false.
Proof. repeat split; reflexivity. Qed.

(* The Pool prepares all members before exposing the first successor choice.
   A mixed roster requires the identical verified successor, an exact parent
   link on each member, and every successor payload target. A member reported
   as unreadable has not supplied any evidence. The model does not make
   a nonempty roster complete or assert that digests/barriers are sound. *)
Inductive roster_member :=
| Predecessor (exact_prepare : bool)
| Successor (exact_prepare : bool)
| InvalidMember.

Definition valid_roster_member member :=
  match member with InvalidMember => false | _ => true end.
Definition prepared_member member :=
  match member with Predecessor x | Successor x => x | InvalidMember => false end.
Definition selected_member member :=
  match member with Successor _ => true | _ => false end.

Inductive roster_decision := KeepPredecessor | CompleteSuccessor | RefuseRoster.
Definition decide_roster (complete : bool) (members : list roster_member) :=
  if complete && negb (Nat.eqb (length members) 0) && forallb valid_roster_member members then
    if existsb selected_member members then
      if forallb prepared_member members then CompleteSuccessor else RefuseRoster
    else KeepPredecessor
  else RefuseRoster.

Theorem unselected_prepare_cannot_publish_roster members :
  members <> nil -> forallb valid_roster_member members = true ->
  existsb selected_member members = false ->
  decide_roster true members = KeepPredecessor.
Proof. intros Nonempty Valid Staged. destruct members; [contradiction|].
  unfold decide_roster. simpl length. cbn - [forallb existsb]. now rewrite Valid, Staged.
Qed.

Theorem split_roster_with_exact_prepare_completes :
  decide_roster true [Successor true; Predecessor true] = CompleteSuccessor.
Proof. reflexivity. Qed.

Theorem split_roster_without_exact_prepare_refuses :
  decide_roster true [Successor true; Predecessor false] = RefuseRoster /\
  decide_roster true [InvalidMember; Successor true; Predecessor true] = RefuseRoster /\
  decide_roster false [Successor true] = RefuseRoster.
Proof. repeat split; reflexivity. Qed.

Definition select_prepared member :=
  match member with Predecessor true => Successor true | _ => member end.

Theorem convergence_preserves_selected_roster members :
  decide_roster true members = CompleteSuccessor ->
  decide_roster true (map select_prepared members) = CompleteSuccessor.
Proof.
  unfold decide_roster. rewrite map_length.
  assert (V : forallb valid_roster_member (map select_prepared members) =
              forallb valid_roster_member members).
  { induction members as [|m t IH]; [reflexivity|]. simpl. destruct m as [[|]|[|]|]; simpl; now rewrite ?IH. }
  assert (P : forallb prepared_member (map select_prepared members) =
              forallb prepared_member members).
  { induction members as [|m t IH]; [reflexivity|]. simpl. destruct m as [[|]|[|]|]; simpl; now rewrite ?IH. }
  assert (S : existsb selected_member members = true ->
              existsb selected_member (map select_prepared members) = true).
  { clear V P. induction members as [|m t IH]; [discriminate|]. simpl. destruct m as [[|]|[|]|]; simpl; try reflexivity; exact IH. }
  rewrite V, P. destruct (_ && _ && _); [|discriminate].
  destruct (existsb selected_member members) eqn:E; [now rewrite S|discriminate].
Qed.

Print Assumptions unselected_prepare_cannot_publish_roster.
Print Assumptions split_roster_with_exact_prepare_completes.
Print Assumptions split_roster_without_exact_prepare_refuses.
Print Assumptions convergence_preserves_selected_roster.

(* Each erasure target has its own receipt-named shard. A complete strict
   read fills every slot with that shard before decoding; reconstruction
   cannot make a missing target pass the exact roster check. *)
Section ErasureCheckpoint.
Context {Shard : Type}.
Variable matches : Shard -> Shard -> bool.
Hypothesis exact : forall named stored, matches named stored = true <-> stored = named.

Theorem unselected_stripe_preserves_every_receipted_shard targets :
  Forall (fun (t : Shard * (Shard * list Shard)) => In (fst t) (snd (snd t))) targets ->
  map (fun t => read_checkpoint matches (fst t) (Readable (fst (snd t))) (snd (snd t))) targets =
  map (fun t => Some (fst t)) targets.
Proof.
  intro Retained. induction Retained as [|[named [staged prior]] tail Current Rest IH].
  - reflexivity.
  - change (In named prior) in Current.
    cbn [map fst snd] in *.
    rewrite (replacement_payload_without_receipt matches exact named staged prior Current).
    now rewrite IH.
Qed.
End ErasureCheckpoint.

Print Assumptions unselected_stripe_preserves_every_receipted_shard.

Section SharedCheckpointPrepare.
(* Verify exact immutable bytes and their placement binding, not merely
   an append's presence. The selector and carrier acknowledgement are
   outside this batch. The before/after fields describe media after restart. *)
Record prepare := {
  dependencies_match : bool;
  root_matches : bool;
  receipt_matches : bool;
  terminator_matches : bool;
  real_barrier_completed : bool;
}.

Definition may_select p :=
  dependencies_match p && root_matches p && receipt_matches p &&
  terminator_matches p && real_barrier_completed p.

Inductive recovered := PreparedPredecessor | PreparedSuccessor | RefusePreparedCheckpoint.
Definition open_checkpoint (selected_new : bool) p :=
  if selected_new then
    if dependencies_match p && root_matches p && receipt_matches p &&
       terminator_matches p then PreparedSuccessor else RefusePreparedCheckpoint
  else PreparedPredecessor.

Theorem unselected_batch_never_displaces_acknowledged_predecessor p :
  open_checkpoint false p = PreparedPredecessor.
Proof. reflexivity. Qed.

Theorem exact_durable_prepare_can_select p :
  may_select p = true -> open_checkpoint true p = PreparedSuccessor.
Proof.
  destruct p as [[] [] [] [] []]; cbn; congruence.
Qed.

Theorem invalid_prepare_or_failed_barrier_blocks_selection p :
  (dependencies_match p = false \/ root_matches p = false \/
   receipt_matches p = false \/ terminator_matches p = false \/
   real_barrier_completed p = false) -> may_select p = false.
Proof.
  destruct p as [[] [] [] [] []]; cbn; intuition congruence.
Qed.

Theorem damaged_selected_prepare_refuses_without_fallback p :
  (dependencies_match p = false \/ root_matches p = false \/
   receipt_matches p = false \/ terminator_matches p = false) ->
  open_checkpoint true p = RefusePreparedCheckpoint.
Proof.
  destruct p as [[] [] [] [] []]; cbn; intuition congruence.
Qed.

Print Assumptions unselected_batch_never_displaces_acknowledged_predecessor.
Print Assumptions exact_durable_prepare_can_select.
Print Assumptions invalid_prepare_or_failed_barrier_blocks_selection.
Print Assumptions damaged_selected_prepare_refuses_without_fallback.
End SharedCheckpointPrepare.

Section FinalSelectorWitness.
(* The final barrier is necessary but is not sufficient after either
   independently synced selector disappears. Each boolean is an exact read of
   one identity-bound current choice after the second sync completed.
   Assume no independent media damage after the corresponding observation. *)
Definition may_acknowledge_selector_pair
    (final_barrier first_exact second_exact : bool) :=
  final_barrier && first_exact && second_exact.

Theorem final_selector_acknowledgement_requires_both_exact
    final_barrier first_exact second_exact :
  may_acknowledge_selector_pair final_barrier first_exact second_exact = true ->
  final_barrier = true /\ first_exact = true /\ second_exact = true.
Proof. now destruct final_barrier, first_exact, second_exact. Qed.

Theorem lost_first_selector_blocks_acknowledgement final_barrier second_exact :
  may_acknowledge_selector_pair final_barrier false second_exact = false.
Proof. now destruct final_barrier. Qed.

Theorem lost_second_selector_blocks_acknowledgement final_barrier first_exact :
  may_acknowledge_selector_pair final_barrier first_exact false = false.
Proof. now destruct final_barrier, first_exact. Qed.

Print Assumptions final_selector_acknowledgement_requires_both_exact.
Print Assumptions lost_first_selector_blocks_acknowledgement.
Print Assumptions lost_second_selector_blocks_acknowledgement.
End FinalSelectorWitness.

(* Online publication may not infer repair authority from an observed
   mismatch. A recovered repair ticket names only the damaged slot. *)
Section LiveSelectorPredecessor.
Definition may_overwrite_first (repair_ticket first_matches mate_matches : bool) :=
  if repair_ticket then first_matches else first_matches && mate_matches.

Theorem no_live_overwrite_after_losing_mate first :
  may_overwrite_first false first false = false.
Proof. destruct first; reflexivity. Qed.

Theorem cold_repair_requires_exact_survivor mate :
  may_overwrite_first true false mate = false.
Proof. reflexivity. Qed.

Theorem settled_pair_admits_publication :
  may_overwrite_first false true true = true.
Proof. reflexivity. Qed.

(* The cold ticket authorizes a repair write, not publication. After the
   repair sync, require the original and the repaired copy again before
   either can be overwritten by a successor. *)
Definition may_leave_receipt_repair survivor_after repaired_after :=
  may_overwrite_first false survivor_after repaired_after.

Theorem receipt_repair_cannot_authorize_selection_if_either_copy_is_lost
    survivor_after repaired_after :
  may_leave_receipt_repair survivor_after repaired_after = true <->
  survivor_after = true /\ repaired_after = true.
Proof. destruct survivor_after, repaired_after; simpl; intuition discriminate. Qed.

Print Assumptions no_live_overwrite_after_losing_mate.
Print Assumptions cold_repair_requires_exact_survivor.
Print Assumptions settled_pair_admits_publication.
Print Assumptions receipt_repair_cannot_authorize_selection_if_either_copy_is_lost.
End LiveSelectorPredecessor.
