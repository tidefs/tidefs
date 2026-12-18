(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat.
From Stdlib Require Import List Bool.
Import ListNotations.
Require Import ReceiptedCheckpoint.

(* The sole admitted member has one current receipt. Its payload is
   independently verified against that receipt before pruning can begin.
   Both selector outcomes use that same receipt. An exact obligation can be
   released with its row only when the superior authority is selected. *)
Section Retention.
Context {Payload : Type}.
Variable matches : Payload -> Payload -> bool.
Hypothesis exact : forall named stored, matches named stored = true <-> stored = named.

Definition retained {Record : Type} (converged : bool)
    (hold : Record -> bool) (history : list Record) : list Record :=
  if converged then filter hold history else history.

Theorem interrupted_replacement_retains_all_history {Record : Type} hold (history : list Record) :
  retained false hold history = history.
Proof. reflexivity. Qed.

Theorem exact_hold_never_omitted {Record : Type} converged hold (history : list Record) record :
  hold record = true -> In record history -> In record (retained converged hold history).
Proof. intros H I. destruct converged; simpl; auto. apply filter_In; auto. Qed.

Theorem verified_current_pair_does_not_depend_on_history named latest hold prior committed :
  matches named latest = true ->
  read_checkpoint matches named (Readable latest) (retained committed hold prior) = Some named.
Proof. intro M. simpl. rewrite M. now apply exact in M as ->. Qed.

Definition obligation_retained selected held authorized := negb (selected && negb held && authorized).

Theorem no_freed_lifetime_with_a_visible_obligation selected held authorized :
  obligation_retained selected held authorized = false ->
  selected = true /\ held = false /\ authorized = true.
Proof. now destruct selected, held, authorized. Qed.
End Retention.

(* The singleton's append history is the sole cleanup authority for its
   canonical checkpoint pair; preparing a new root does not authorize reclaim.
   The current exact pair, and every independently held location, are mandatory
   in the new inventory. If the inventory is not durably selected the old
   inventory still owns every prior address. No per-append retirement row is
   needed for records with this closed set of recovery and hold authorities. *)
Section CheckpointDebt.
Context {Record : Type}.
Variable mandatory : Record -> bool.

Definition allocatable_after_projection verified_pair selected
    (history : list Record) (r : Record) :=
  ~ In r (retained (verified_pair && selected) mandatory history).

Theorem unselected_checkpoint_record_is_not_allocatable verified_pair history r :
  In r history -> ~ allocatable_after_projection verified_pair false history r.
Proof. unfold allocatable_after_projection. now rewrite andb_false_r. Qed.

Theorem record_release_requires_verified_pair_and_durable_selection
    verified_pair selected history r :
  In r history -> allocatable_after_projection verified_pair selected history r ->
  verified_pair = true /\ selected = true /\ mandatory r = false.
Proof.
  unfold allocatable_after_projection.
  intros I Release. destruct verified_pair, selected; simpl in *; try contradiction.
  repeat split. destruct (mandatory r) eqn:M; auto.
  exfalso. apply Release, filter_In. auto.
Qed.

Theorem mandatory_checkpoint_record_survives_both_selectors verified_pair selected history r :
  In r history -> mandatory r = true ->
  ~ allocatable_after_projection verified_pair selected history r.
Proof.
  unfold allocatable_after_projection. intros I M Release. apply Release.
  now apply exact_hold_never_omitted.
Qed.
End CheckpointDebt.

(* The same imported Pool authenticates the superseded selected receipts and
   installs their projection. Decoding the current root and authenticating
   every retained volume branch is the caller's obligation. A detached pin
   without independently durable nomination evidence defers consumption. *)
Definition named_candidate activated current_or_snapshot pinned :=
  activated && negb current_or_snapshot && negb pinned.

Theorem named_omission_requires_activated_unreachable_birth activated reachable pinned :
  named_candidate activated reachable pinned = true ->
  activated = true /\ reachable = false /\ pinned = false.
Proof. now destruct activated, reachable, pinned. Qed.

Definition consume_named_history same_owner complete_scan detached all_pairs selected :=
  same_owner && complete_scan && negb detached && all_pairs && selected.

Theorem named_history_survives_partial_or_unselected_checkpoint owner scan detached pairs selected :
  owner = false \/ scan = false \/ detached = true \/ pairs = false \/ selected = false ->
  consume_named_history owner scan detached pairs selected = false.
Proof. now destruct owner, scan, detached, pairs, selected; cbn; intuition discriminate. Qed.

(* On a mounted singleton or complete mirror the ordinary Pool root can
   select a release cursor before the raw inventory drops the earlier
   nominations. The cursor holds only
   object keys; the inventory must still keep all pinned objects. Assume
   pins come from selected immutable graphs, and both selectors preserve
   their predecessors until selection. Staging a cursor is not selection. *)
Section DetachedCursor.
Context {Key : Type}.
Variables pinned reachable owned_by_cursor : Key -> bool.

Definition hold_for_checkpoint k := pinned k || reachable k || owned_by_cursor k.

Definition unowned_pin k := pinned k && negb (reachable k || owned_by_cursor k).

Definition successor_cursor published k :=
  owned_by_cursor k || (published && unowned_pin k).

Theorem detached_pin_never_omitted (history : list Key) selected k :
  pinned k = true -> In k history ->
  In k (retained selected hold_for_checkpoint history).
Proof. intros P I. apply exact_hold_never_omitted; [unfold hold_for_checkpoint; now rewrite P | exact I]. Qed.

Theorem detached_pin_nomination_survives_the_two_selectors published selected k :
  pinned k = true -> reachable k = false ->
  (selected = true -> unowned_pin k = true -> published = true) ->
  negb selected || successor_cursor published k = true.
Proof.
  unfold successor_cursor, unowned_pin.
  intros P R Ordered. rewrite P, R in *. simpl in *.
  destruct selected, (owned_by_cursor k); simpl in *; auto.
  rewrite andb_true_r. now apply Ordered.
Qed.

(* Each member selects its own inventory. The mounted owner first selects
   the cursor through the ordinary mirrored root path, then protects the
   exact held graph in both inventory plans. For each member, the old
   history or the cursor preserves the nomination, even at a split cut. *)
Theorem detached_pin_mirror_cut_keeps_bytes_and_nominations published left right a b k :
  pinned k = true -> reachable k = false -> In k a -> In k b ->
  (left || right = true -> unowned_pin k = true -> published = true) ->
  In k (retained left hold_for_checkpoint a) /\
  In k (retained right hold_for_checkpoint b) /\
  (negb left || successor_cursor published k = true) /\
  (negb right || successor_cursor published k = true).
Proof.
  intros P R A B Ordered. repeat split.
  - now apply detached_pin_never_omitted.
  - now apply detached_pin_never_omitted.
  - apply detached_pin_nomination_survives_the_two_selectors; auto.
    intros L U. apply Ordered; [now rewrite L|exact U].
  - apply detached_pin_nomination_survives_the_two_selectors; auto.
    intros H U. apply Ordered; [now rewrite H, orb_true_r|exact U].
Qed.

Theorem unrelated_nominated_key_can_retire (history : list Key) k :
  pinned k = false -> reachable k = false -> owned_by_cursor k = false ->
  ~ In k (retained true hold_for_checkpoint history).
Proof.
  intros P R C H. apply filter_In in H as [_ H].
  unfold hold_for_checkpoint in H. now rewrite P, R, C in H.
Qed.
End DetachedCursor.

Print Assumptions detached_pin_never_omitted.
Print Assumptions detached_pin_nomination_survives_the_two_selectors.
Print Assumptions detached_pin_mirror_cut_keeps_bytes_and_nominations.
Print Assumptions unrelated_nominated_key_can_retire.

(* The owner admits the whole scan or keeps all named nomination history.
   Bounds apply before reading the plan or copying histories. A bounded
   lifecycle cursor still needs an exact plan count after authentication. *)
Definition admit_named_work limit historical_roots receipt_births plan_keys :=
  Nat.leb historical_roots limit && Nat.leb receipt_births limit &&
  Nat.leb plan_keys limit.

Theorem named_budget_refusal_preserves_nomination_history
    limit roots receipts plan_keys owner detached pairs selected :
  admit_named_work limit roots receipts plan_keys = false ->
  consume_named_history owner (admit_named_work limit roots receipts plan_keys)
    detached pairs selected = false.
Proof. intro H. rewrite H. apply named_history_survives_partial_or_unselected_checkpoint. auto. Qed.

(* The standalone carrier lends the same owner to one pressure-driven
   singleton pass only after serving starts. A pending foreground claim
   keeps its original allocation window; join precedes custody return. *)
Definition standalone_tick serving local_singleton owner_open pending due :=
  serving && local_singleton && owner_open && negb pending && due.

Theorem standalone_tick_preserves_admission serving singleton open pending due :
  standalone_tick serving singleton open pending due = true ->
  serving = true /\ singleton = true /\ open = true /\ pending = false /\ due = true.
Proof. now destruct serving, singleton, open, pending, due. Qed.

(* The admission path cannot skip an eligible pass merely because the idle
   worker missed the owner. Its pass is before a new claim, never in flush. *)
Definition standalone_admission local_singleton owner_open pending due :=
  standalone_tick true local_singleton owner_open pending due.

Theorem standalone_clean_admission_services_due_work singleton open pending due :
  singleton = true -> open = true -> pending = false -> due = true ->
  standalone_admission singleton open pending due = true.
Proof. now intros -> -> -> ->. Qed.

(* Live selection requires exact reads of both canonical receipt witnesses.
   A complete differing read dominates an I/O failure; unlike cold import,
   live retirement may not choose the other copy or repair on suspicion. *)
Inductive ReceiptObservation := ExactReceipt | DifferentReceipt | UnreadableReceipt.
Inductive CheckpointAdmission := Install | Defer | Fence.

Definition admit_live_receipt_pair first mate :=
  match first, mate with
  | DifferentReceipt, _ | _, DifferentReceipt => Fence
  | ExactReceipt, ExactReceipt => Install
  | _, _ => Defer
  end.

Theorem only_exact_live_receipt_pair_allows_install first mate :
  admit_live_receipt_pair first mate = Install <->
    first = ExactReceipt /\ mate = ExactReceipt.
Proof. destruct first, mate; cbn; intuition discriminate. Qed.

Theorem any_different_live_receipt_copy_fences first mate :
  first = DifferentReceipt \/ mate = DifferentReceipt ->
  admit_live_receipt_pair first mate = Fence.
Proof. destruct first, mate; cbn; intuition discriminate. Qed.

Print Assumptions only_exact_live_receipt_pair_allows_install.
Print Assumptions any_different_live_receipt_copy_fences.

(* On a complete mirror, each inventory selects addresses only on its own
   member. Mixed inventory epochs do not select a different Pool receipt.
   Assume exact roster/receipt comparison, authentication of the nominated
   ancestry, and a complete protection set under one owner. These facts are
   established outside the model. Media must retain the old inventory until
   its replacement is selected and retain all projected records thereafter. *)
Section MirrorNamedCheckpoint.
Context {Record : Type}.
Variable mandatory : Record -> bool.
Variable nominated : Record -> bool.

Definition mirror_admitted owner complete_roster exact_a exact_b ancestry complete_views :=
  owner && complete_roster && exact_a && exact_b && ancestry && complete_views.

Definition mirror_projection admitted selected (records : list Record) :=
  retained (admitted && selected) (fun r => mandatory r || negb (nominated r)) records.

Theorem mirror_release_requires_roster_and_member_selection
    owner roster exact_a exact_b ancestry views selected records r :
  In r records ->
  ~ In r (mirror_projection (mirror_admitted owner roster exact_a exact_b ancestry views)
                            selected records) ->
  owner = true /\ roster = true /\ exact_a = true /\ exact_b = true /\
  ancestry = true /\ views = true /\ selected = true /\
  mandatory r = false /\ nominated r = true.
Proof.
  unfold mirror_projection, mirror_admitted, retained.
  intros H Hmissing. repeat rewrite andb_true_iff || rewrite andb_false_r in *.
  destruct owner, roster, exact_a, exact_b, ancestry, views, selected; simpl in *;
    try contradiction.
  destruct (mandatory r) eqn:M, (nominated r) eqn:N; cbn in *; try tauto;
    exfalso; apply Hmissing; apply filter_In; now rewrite M, N.
Qed.

Theorem mirror_cut_keeps_protected_on_both_members admitted a_selected b_selected a b r :
  mandatory r = true -> In r a -> In r b ->
  In r (mirror_projection admitted a_selected a) /\
  In r (mirror_projection admitted b_selected b).
Proof.
  intros H A B. split.
  - unfold mirror_projection. apply exact_hold_never_omitted; [|exact A].
    now rewrite H.
  - unfold mirror_projection. apply exact_hold_never_omitted; [|exact B].
    now rewrite H.
Qed.

Theorem mirror_cut_keeps_unselected_members_entire_inventory admitted selected a b :
  (mirror_projection admitted selected a, mirror_projection admitted false b) =
  (mirror_projection admitted selected a, b).
Proof. unfold mirror_projection. now rewrite andb_false_r. Qed.
End MirrorNamedCheckpoint.

(* A surviving ancestry chain is still evidence after the other member
   selects a pruned inventory. Use both observations, never a guess about
   which member switched first. No staged but unselected prepare nominates. *)
Definition mirror_nominated (ancestor_a ancestor_b : bool) := ancestor_a || ancestor_b.

Theorem surviving_mirror_ancestry_is_not_lost a b :
  a = true \/ b = true -> mirror_nominated a b = true.
Proof. unfold mirror_nominated. now rewrite orb_true_iff. Qed.

Theorem mirror_does_not_nominate_without_a_selected_ancestor a b :
  a = false -> b = false -> mirror_nominated a b = false.
Proof. now intros -> ->. Qed.

Print Assumptions mirror_release_requires_roster_and_member_selection.
Print Assumptions mirror_cut_keeps_protected_on_both_members.
Print Assumptions mirror_cut_keeps_unselected_members_entire_inventory.
Print Assumptions surviving_mirror_ancestry_is_not_lost.
Print Assumptions mirror_does_not_nominate_without_a_selected_ancestor.

(* A pruned predecessor is still the exact current receipt on the lagging
   member. Only the proposed successor needs to retain its exact parent. *)
Definition recover_after_pruning next_parent lagging_current : bool :=
  match next_parent with
  | Some parent => Nat.eqb parent lagging_current
  | None => false
  end.

Theorem mirror_recovery_requires_successors_exact_parent parent current :
  recover_after_pruning parent current = true -> parent = Some current.
Proof.
  destruct parent; simpl; [now intros H; apply Nat.eqb_eq in H; subst | discriminate].
Qed.

Print Assumptions mirror_recovery_requires_successors_exact_parent.

(* A selected inventory can omit a previously verified immutable pair. The
   peer can still advertise that placement lifetime. Accept that exception
   only for the same lifetime and only when both local slots are absent. *)
Definition accepts_omission selected payload receipt exact_peer
    (witness : option nat) candidate : bool :=
  selected && negb payload && negb receipt && exact_peer &&
  match witness with
  | Some observed => Nat.eqb observed candidate
  | None => false
  end.

Theorem admitted_omission_is_exact selected payload receipt exact_peer witness candidate :
  accepts_omission selected payload receipt exact_peer witness candidate = true ->
  selected = true /\ payload = false /\ receipt = false /\
  exact_peer = true /\ witness = Some candidate.
Proof.
  destruct selected, payload, receipt, exact_peer, witness; simpl; try discriminate.
  intros E. apply Nat.eqb_eq in E. now subst.
Qed.

Theorem peer_visibility_bounds_carried_omissions {Lifetime : Type}
    (visible_on_peer : Lifetime -> bool) witnesses lifetime :
  In lifetime (filter visible_on_peer witnesses) -> visible_on_peer lifetime = true.
Proof. now rewrite filter_In; intros [_ H]. Qed.

Print Assumptions admitted_omission_is_exact.
Print Assumptions peer_visibility_bounds_carried_omissions.

Inductive RetirementAuthority := RetirementRefuse | RetirementDefer | RetirementProject.

(* Administrative labels may advance while the same exact current receipt
   remains selected on both members. An older valid receipt cannot prune
   history for a new topology, but is not evidence that publication failed. *)
Definition retirement_authority (exact : bool) receipt_epoch topology_epoch :=
  if exact then
    match Nat.compare receipt_epoch topology_epoch with
    | Eq => RetirementProject | Lt => RetirementDefer | Gt => RetirementRefuse
    end
  else RetirementRefuse.

Theorem exact_older_receipt_defers_retirement receipt_epoch topology_epoch :
  receipt_epoch < topology_epoch ->
  retirement_authority true receipt_epoch topology_epoch = RetirementDefer.
Proof. intro Older. unfold retirement_authority. now apply Nat.compare_lt_iff in Older as ->. Qed.

Theorem retirement_projection_uses_current_epoch exact receipt_epoch topology_epoch :
  retirement_authority exact receipt_epoch topology_epoch = RetirementProject ->
  exact = true /\ receipt_epoch = topology_epoch.
Proof.
  destruct exact; unfold retirement_authority; try discriminate.
  destruct (Nat.compare receipt_epoch topology_epoch) eqn:E; try discriminate.
  now apply Nat.compare_eq_iff in E.
Qed.

Print Assumptions exact_older_receipt_defers_retirement.
Print Assumptions retirement_projection_uses_current_epoch.

(* Current projection and historical nomination are different authorities.
   Once the current receipt is exact for this topology, an older selected
   ancestor with the same physical roster may nominate candidates only.
   [exact] includes authenticated ancestry, receipt structure and payload
   verification. Epochs cannot decrease along the selected ancestry. *)
Definition historical_nomination exact same_roster previous_epoch historical_epoch current_epoch :=
  exact && same_roster && (previous_epoch <=? historical_epoch) &&
  (historical_epoch <=? current_epoch).

Theorem same_roster_older_ancestor_nominates previous_epoch historical_epoch current_epoch :
  previous_epoch <= historical_epoch -> historical_epoch < current_epoch ->
  historical_nomination true true previous_epoch historical_epoch current_epoch = true /\
  retirement_authority true historical_epoch current_epoch = RetirementDefer.
Proof.
  intros Ordered Older. split.
  - unfold historical_nomination. simpl. rewrite andb_true_iff, !Nat.leb_le. split; [exact Ordered | now apply Nat.lt_le_incl].
  - now apply exact_older_receipt_defers_retirement.
Qed.

Theorem history_rejects_unknown_roster_or_epoch exact roster previous_epoch historical_epoch current_epoch :
  historical_nomination exact roster previous_epoch historical_epoch current_epoch = true ->
  exact = true /\ roster = true /\ previous_epoch <= historical_epoch /\ historical_epoch <= current_epoch.
Proof.
  unfold historical_nomination. now rewrite !andb_true_iff, !Nat.leb_le; intros [[[? ?] ?] ?].
Qed.

Print Assumptions same_roster_older_ancestor_nominates.
Print Assumptions history_rejects_unknown_roster_or_epoch.

(* A queue handoff binds a specific old physical birth to a replacement.
   An older-epoch row needs that exact replacement on this member's
   authenticated same-roster chain, not just a generation below the ceiling.
   [matches] includes its epoch, generation, payload length and digest. *)
Definition older_queue_release current_authority older same_birth eligible unheld
    (matches : nat -> bool) (selected_same_roster : list nat) :=
  current_authority && older && same_birth && eligible && unheld &&
  existsb matches selected_same_roster.

Theorem older_queue_release_needs_exact_selected_replacement
    current older same_birth eligible unheld matches selected :
  older_queue_release current older same_birth eligible unheld matches selected = true ->
  current = true /\ older = true /\ same_birth = true /\ eligible = true /\ unheld = true /\
  exists receipt, In receipt selected /\ matches receipt = true.
Proof.
  unfold older_queue_release. rewrite !andb_true_iff, existsb_exists.
  intros [[[[[? ?] ?] ?] ?] ?]. tauto.
Qed.

Theorem older_queue_release_without_ancestor current older birth eligible unheld matches :
  older_queue_release current older birth eligible unheld matches [] = false.
Proof. unfold older_queue_release. simpl. now rewrite andb_false_r. Qed.

Print Assumptions older_queue_release_needs_exact_selected_replacement.
Print Assumptions older_queue_release_without_ancestor.

(* A bounded direct mirror append creates no new queue authority for its
   canonical predecessor. Its physical history is owned by both inventories.
   A later projection uses the already-verified current pair on the full roster
   and the local inventory barrier. The mandatory predicate includes that
   member's current selection, any held birth, and any unresolved old row. *)
Section InventoryOwnedMirrorPredecessor.
Context {Record : Type}.
Variable mandatory : Record -> bool.

Definition canonical_mirror_projection complete_roster left_exact right_exact local_selected :=
  retained (complete_roster && left_exact && right_exact && local_selected) mandatory.

Theorem mirror_root_publication_does_not_release_predecessor roster a b history :
  canonical_mirror_projection roster a b false history = history.
Proof. unfold canonical_mirror_projection. now rewrite andb_false_r. Qed.

Theorem unqueued_mirror_birth_release_requires_current_roster roster a b selected history birth :
  In birth history ->
  ~ In birth (canonical_mirror_projection roster a b selected history) ->
  roster = true /\ a = true /\ b = true /\ selected = true /\ mandatory birth = false.
Proof.
  intros H Gone.
  assert (Released : allocatable_after_projection mandatory (roster && a && b) selected history birth)
    by exact Gone.
  apply record_release_requires_verified_pair_and_durable_selection in Released; [|exact H].
  repeat rewrite andb_true_iff in Released. tauto.
Qed.

Print Assumptions mirror_root_publication_does_not_release_predecessor.
Print Assumptions unqueued_mirror_birth_release_requires_current_roster.
End InventoryOwnedMirrorPredecessor.

(* The filesystem nominates immutable objects after protecting every
   selectable view. The Pool checks each member's exact slot; the first
   selected omission carries its peer's receipt identity but does not
   complete the queue item. A retry may see an absent pair only through
   a selected inventory (or with both members already absent). *)
Definition file_retirement_nominated queued retained permitted :=
  queued && negb retained && permitted.

Inductive FileMemberState := FilePairPresent | FilePairAbsent | FilePairUncertain.

Definition select_file_omission selected exact_peer state :=
  match state with
  | FilePairPresent => if selected && exact_peer then FilePairAbsent else FilePairPresent
  | other => other
  end.

Definition mirror_file_queue_complete authorized left right :=
  authorized && match left, right with
                | FilePairAbsent, FilePairAbsent => true
                | _, _ => false
                end.

Theorem mirror_file_ack_needs_selected_absence_on_both queued retained permitted left right :
  mirror_file_queue_complete (file_retirement_nominated queued retained permitted) left right = true ->
  queued = true /\ retained = false /\ permitted = true /\
  left = FilePairAbsent /\ right = FilePairAbsent.
Proof. now destruct queued, retained, permitted, left, right. Qed.

Theorem mirror_file_cut_after_first_keeps_queue authorized :
  mirror_file_queue_complete authorized
    (select_file_omission true true FilePairPresent)
    (select_file_omission false true FilePairPresent) = false.
Proof. now destruct authorized. Qed.

Theorem mirror_file_uncertain_pair_is_not_absence selected exact :
  select_file_omission selected exact FilePairUncertain = FilePairUncertain.
Proof. reflexivity. Qed.

Print Assumptions mirror_file_ack_needs_selected_absence_on_both.
Print Assumptions mirror_file_cut_after_first_keeps_queue.
Print Assumptions mirror_file_uncertain_pair_is_not_absence.

(* Switching raw windows changes usable append credit. Do not select a
   mirror retirement window under an outstanding foreground reservation. *)
Definition mirror_file_checkpoint_due due has_reservation :=
  due && negb has_reservation.

Theorem mirror_file_checkpoint_preserves_outstanding_credit due :
  mirror_file_checkpoint_due due true = false.
Proof. now destruct due. Qed.

Print Assumptions mirror_file_checkpoint_preserves_outstanding_credit.

Module FundedMirrorTurn.
(* Each member may select a new physical inventory without changing the
   canonical root. Before installing either projection, require that both
   plans preserve the full floor and the next-publication workspace. A
   mixed selection keeps the root readable but cannot fund a new write. *)
Definition funded floor workspace left right :=
  Nat.leb (floor + workspace) left && Nat.leb (floor + workspace) right.

Theorem no_peer_budget_transfer floor workspace left right :
  funded floor workspace left right = true ->
  floor + workspace <= left /\ floor + workspace <= right.
Proof. unfold funded. now rewrite andb_true_iff, !Nat.leb_le. Qed.

Definition may_retry funded_plans left_selected right_selected :=
  funded_plans && left_selected && right_selected.

Theorem split_turn_cannot_fund_new_write planned left right :
  left = false \/ right = false -> may_retry planned left right = false.
Proof. intros [H | H]; unfold may_retry; rewrite H; destruct planned, left, right; reflexivity. Qed.

Print Assumptions no_peer_budget_transfer.
Print Assumptions split_turn_cannot_fund_new_write.
(* An abandoned fill quote cannot suppress a later discard after selection.
   Each failed discard quote is still tied to an already selected root. *)
Definition distinct_discard_turn last candidate := negb (Nat.eqb last candidate).
Theorem same_selected_root_does_not_repeat_turn selected :
  distinct_discard_turn selected selected = false.
Proof. unfold distinct_discard_turn. now rewrite Nat.eqb_refl. Qed.
Print Assumptions same_selected_root_does_not_repeat_turn.
End FundedMirrorTurn.

Module SeparateMirrorSeal.
Definition retains_after_seal requested complete label_current parent_current sealed verified :=
  requested && complete && label_current && parent_current && sealed && verified.

Theorem no_handoff_requires_verified_current_pair requested complete label_current parent_current sealed verified :
  retains_after_seal requested complete label_current parent_current sealed verified = true ->
  requested = true /\ complete = true /\ label_current = true /\ parent_current = true /\
  sealed = true /\ verified = true.
Proof. unfold retains_after_seal. repeat rewrite andb_true_iff. intuition. Qed.

(* The separate seal and publication can add births; neither retires a
   prior birth. Exact omission belongs to later inventory selection. *)
Theorem old_birth_kept_during_mirror_append (old staged : list nat) birth :
  In birth old -> In birth (old ++ staged).
Proof. intros H. apply in_or_app. now left. Qed.
Definition carries_on_selected_tail requested selected_tail := requested && selected_tail.
Theorem serial_tail_cannot_request_inventory_handoff requested :
  carries_on_selected_tail requested false = false.
Proof. now destruct requested. Qed.
Print Assumptions serial_tail_cannot_request_inventory_handoff.
Print Assumptions no_handoff_requires_verified_current_pair.
Print Assumptions old_birth_kept_during_mirror_append.
End SeparateMirrorSeal.
