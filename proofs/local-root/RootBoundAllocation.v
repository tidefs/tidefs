(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* One Pool selector chooses the root. A verified root identifies both the
   exact logical references and the physical births that remain occupied.
   Assume data and metadata verification, and terminal exclusion by the
   current member owner; this model does not implement any of those. *)
Record body := Body { address : nat; birth : nat }.
Record root := Root { mappings : list body; retained : list body; occupied : list body }.
Definition covers r := forall b, In b (mappings r ++ retained r) -> In b (occupied r).
Definition recover (old new : root) (selected verified : bool) :=
  if selected then if verified then Some new else None else Some old.
Definition free_address r offset := forall b, In b (occupied r) -> address b <> offset.

Theorem no_half_transition old new verified : recover old new false verified = Some old.
Proof. reflexivity. Qed.

Theorem damaged_selected_state_never_falls_back old new : recover old new true false = None.
Proof. reflexivity. Qed.

Theorem retained_body_cannot_be_reissued old new visible offset :
  recover old new true true = Some visible -> covers new -> free_address visible offset ->
  forall b, address b = offset -> ~ In b (retained new).
Proof.
  intros H C F b E R. inversion H; subst. apply (F b); [apply C, in_or_app; auto|reflexivity].
Qed.

Theorem released_address_changes_birth offset old next : old < next -> Body offset old <> Body offset next.
Proof. intros H E. inversion E. lia. Qed.

(* The raw append geometry and the group are disjoint, independent of how
   many roots refer to the group. Releasing a body never changes geometry. *)
Definition excludes lo hi start stop := stop <= lo \/ hi <= start.
Theorem ordinary_window_cannot_touch_group lo hi start stop offset :
  excludes lo hi start stop -> lo <= offset < hi -> ~ (start <= offset < stop).
Proof. unfold excludes. lia. Qed.

Print Assumptions no_half_transition.
Print Assumptions damaged_selected_state_never_falls_back.
Print Assumptions retained_body_cannot_be_reissued.
Print Assumptions released_address_changes_birth.
Print Assumptions ordinary_window_cannot_touch_group.

(* An independently named clone can keep a snapshot's exact source after
   the original name is removed. Model the projected edges as the union of
   live and retained source rows, not a count of the entries being removed. *)
Definition protected_rows live (sources : list (list body)) := live ++ concat sources.

Theorem one_surviving_source_protects_birth live sources surviving b :
  In surviving sources -> In b surviving -> In b (protected_rows live sources).
Proof.
  intros H R. apply in_or_app. right. apply in_concat.
  exists surviving. auto.
Qed.

Theorem tentative_release_cannot_supply_a_free_address old candidate offset b :
  covers old -> In b (retained old) -> address b = offset ->
  forall visible, recover old candidate false true = Some visible ->
    ~ free_address visible offset.
Proof.
  intros C R E visible H Free. inversion H; subst.
  apply (Free b); [apply C, in_or_app; auto|reflexivity].
Qed.

Print Assumptions one_surviving_source_protects_birth.
Print Assumptions tentative_release_cannot_supply_a_free_address.

(* Durable release and terminal I/O release are different facts. A reader
   can hold the slot of an old birth after no selected root names it. *)
Definition may_issue r (pins : list body) offset :=
  free_address r offset /\ forall b, In b pins -> address b <> offset.

Theorem outstanding_read_excludes_slot r pins b :
  In b pins -> ~ may_issue r pins (address b).
Proof. intros H [_ P]. exact ((P b H) eq_refl). Qed.

Theorem terminal_read_drops_only_its_pin r pins b :
  free_address r (address b) ->
  (forall other, In other pins -> address other <> address b) ->
  may_issue r pins (address b).
Proof. split; assumption. Qed.

Print Assumptions outstanding_read_excludes_slot.
Print Assumptions terminal_read_drops_only_its_pin.

(* The provider moves bytes to a held position. None of its events,
   including a terminal result, chooses the canonical root. *)
Inductive write_custody := Posted | Terminal | Verified.
Definition provider_finished custody (terminal : bool) :=
  match custody, terminal with Posted, true => Terminal | _, _ => custody end.
Definition check_write custody (sync_ok exact_frame : bool) :=
  match custody, sync_ok && exact_frame with Terminal, true => Verified | _, _ => custody end.
Definition publish_write (old next : root) custody (current exact_binding selected : bool) :=
  match custody, current && exact_binding && selected with
  | Verified, true => next
  | _, _ => old
  end.

Theorem unjoined_write_cannot_select old next current binding selected :
  publish_write old next (check_write Posted true true) current binding selected = old.
Proof. reflexivity. Qed.

Theorem provider_completion_alone_cannot_select old next current binding selected :
  publish_write old next (provider_finished Posted true) current binding selected = old.
Proof. reflexivity. Qed.

Theorem wrong_binding_cannot_select old next custody current selected :
  publish_write old next custody current false selected = old.
Proof. destruct custody, current; reflexivity. Qed.

Theorem verified_exact_write_can_select old next :
  publish_write old next (check_write (provider_finished Posted true) true true)
    true true true = next.
Proof. reflexivity. Qed.

Print Assumptions unjoined_write_cannot_select.
Print Assumptions provider_completion_alone_cannot_select.
Print Assumptions wrong_binding_cannot_select.
Print Assumptions verified_exact_write_can_select.

(* Before the write reply, each proposal has a physical reservation but
   contributes no edits to the live inode or the selected filesystem root.
   This models that boundary, not the general mutable dirty overlay. *)
Definition include_fresh b r :=
  Root (b :: mappings r) (retained r) (b :: occupied r).

Theorem one_ready_write_can_select_without_the_held_write old held ready :
  covers old -> free_address old (address held) ->
  address ready <> address held ->
  let visible := publish_write old (include_fresh ready old) Verified true true true in
  In ready (mappings visible) /\ ~ In held (mappings visible) /\
  ~ may_issue visible [held] (address held).
Proof.
  intros Covered Free Distinct. cbn. split; [now left|]. split.
  - intros [E | H].
    + subst ready. contradiction.
    + apply (Free held); [apply Covered, in_or_app; now left|reflexivity].
  - apply outstanding_read_excludes_slot. now left.
Qed.

Theorem discarded_held_write_leaves_the_peer_selected old held ready :
  let peer := include_fresh ready old in
  publish_write peer (include_fresh held peer) Verified false true true = peer.
Proof. reflexivity. Qed.

Print Assumptions one_ready_write_can_select_without_the_held_write.
Print Assumptions discarded_held_write_leaves_the_peer_selected.

(* Reply lifetime and physical custody are independent for each job. *)
Inductive read_job := AwaitingReply (frame : body) | AwaitingTerminal (frame : body).
Definition job_pin job :=
  match job with AwaitingReply b | AwaitingTerminal b => b end.
Definition timeout_read job := AwaitingTerminal (job_pin job).

Theorem timed_out_read_remains_pinned_after_peer_completion r a b :
  let before := map job_pin [AwaitingReply a; AwaitingReply b] in
  let after := map job_pin [timeout_read (AwaitingReply a)] in
  (forall offset, may_issue r before offset -> may_issue r after offset) /\
  ~ may_issue r after (address a) /\
  (address b <> address a -> free_address r (address b) -> may_issue r after (address b)).
Proof.
  cbn. split.
  - intros offset [Free Pins]. split; [exact Free|].
    intros other H. apply Pins. cbn in *. tauto.
  - split.
    + apply outstanding_read_excludes_slot. now left.
    + intros Distinct Free. apply terminal_read_drops_only_its_pin; [exact Free|].
      intros other [-> | H]; [congruence|contradiction].
Qed.

Print Assumptions timed_out_read_remains_pinned_after_peer_completion.

(* One member barrier covers both writes only after the worker transfers
   the body and the owner stages the parent on the same member. The exact
   readbacks are separate from that shared witness. *)
Definition seal_body_and_parent custody same_member parent_staged barrier body_exact parent_exact :=
  check_write custody (same_member && parent_staged && barrier) (body_exact && parent_exact).

Theorem new_root_requires_both_readbacks old next custody member staged barrier body parent current binding select :
  publish_write old next (seal_body_and_parent custody member staged barrier body parent)
    current binding select <> old ->
  (custody = Terminal \/ custody = Verified) /\
  (custody = Terminal -> member = true /\ staged = true /\ barrier = true /\ body = true /\ parent = true).
Proof.
  destruct custody, member, staged, barrier, body, parent, current, binding, select;
    cbv [publish_write seal_body_and_parent check_write andb]; intuition congruence.
Qed.

Print Assumptions new_root_requires_both_readbacks.

(* The group is one reserved span with an injective slot-to-address map.
   The recovery directory and the live allocator use the same stride. *)
Definition slot_address base stride slot := base + slot * stride.

Theorem bounded_group_slots_are_disjoint base stride left right offset :
  0 < stride -> left < right ->
  slot_address base stride left <= offset < slot_address base stride (S left) ->
  ~ (slot_address base stride right <= offset < slot_address base stride (S right)).
Proof. unfold slot_address; intros; nia. Qed.

Theorem bounded_group_slot_stays_in_reserved_span base stride slots slot offset :
  0 < stride -> slot < slots ->
  slot_address base stride slot <= offset < slot_address base stride (S slot) ->
  base <= offset < slot_address base stride slots.
Proof. unfold slot_address; intros; nia. Qed.

Definition has_slot (bodies : list body) slot := exists b, In b bodies /\ address b = slot.
Definition detached_group_free r pending reads writes slot :=
  ~ has_slot (occupied r ++ pending ++ reads ++ writes) slot.

Theorem group_free_excludes_selected_and_in_flight r pending reads writes slot b :
  detached_group_free r pending reads writes slot ->
  In b (occupied r ++ pending ++ reads ++ writes) -> address b <> slot.
Proof. intros Free Held At; apply Free; exists b; auto. Qed.

Print Assumptions bounded_group_slots_are_disjoint.
Print Assumptions bounded_group_slot_stays_in_reserved_span.
Print Assumptions group_free_excludes_selected_and_in_flight.

(* A cached edge belongs to one checked receipt/payload witness, one
   authenticated parent checksum, and one exact child birth and checksum.
   Authentication of the new manifest and physical witness freshness are
   obligations of the caller; this rule does not check the member bytes. *)
Record parent_edge := ParentEdge {
  parent_witness : nat;
  parent_checksum : nat;
  child_key : nat;
  child_generation : nat;
  child_checksum : nat
}.

Definition may_reuse_edge (checked current : parent_edge) : bool :=
  Nat.eqb (parent_witness checked) (parent_witness current) &&
  Nat.eqb (parent_checksum checked) (parent_checksum current) &&
  Nat.eqb (child_key checked) (child_key current) &&
  Nat.eqb (child_generation checked) (child_generation current) &&
  Nat.eqb (child_checksum checked) (child_checksum current).

Theorem reuse_requires_exact_checked_parent_edge checked current :
  may_reuse_edge checked current = true -> checked = current.
Proof.
  destruct checked, current; unfold may_reuse_edge; simpl.
  repeat rewrite andb_true_iff. repeat rewrite Nat.eqb_eq.
  intuition congruence.
Qed.

Print Assumptions reuse_requires_exact_checked_parent_edge.

(* The selected index is the full directory. Unchanged groups inherit
   checked edges; a staged change does not replace one group in isolation. *)
Definition group_index := nat -> nat.
Definition select_group_index (selected dependencies_exact : bool) (old next : group_index) :=
  if selected then if dependencies_exact then Some next else None else Some old.

Theorem unselected_group_updates_keep_all_old_edges old next exact :
  select_group_index false exact old next = Some old.
Proof. reflexivity. Qed.

Theorem selected_index_rejects_missing_group old next :
  select_group_index true false old next = None.
Proof. reflexivity. Qed.

Theorem inherited_group_retains_the_same_edge (old next : group_index) group :
  old group = next group ->
  forall index, select_group_index true true old next = Some index -> index group = old group.
Proof. intros Equal index Selected. inversion Selected; subst; symmetry; exact Equal. Qed.

Print Assumptions unselected_group_updates_keep_all_old_edges.
Print Assumptions selected_index_rejects_missing_group.
Print Assumptions inherited_group_retains_the_same_edge.

(* The live-only optimization inherits a row from the exact selected base.
   Association equality includes the signed parent and child rows, not their
   ordinal positions. Snapshot ownership uses the full projection. *)
Definition live_delta (prior next : option parent_edge) (pending : bool) :=
  pending = true \/ prior <> next.

Theorem unaffected_live_edge_inherits_exact_association prior next pending :
  ~ live_delta prior next pending -> prior = next /\ pending = false.
Proof.
  unfold live_delta. intros H. split.
  - assert (forall a b : parent_edge, {a = b} + {a <> b}) as EdgeEq.
    { decide equality; apply Nat.eq_dec. }
    assert ({prior = next} + {prior <> next}) as Eq.
    { decide equality; apply EdgeEq. }
    destruct Eq; auto. exfalso. apply H. auto.
  - destruct pending; auto. exfalso. apply H. auto.
Qed.

Theorem pending_live_body_is_always_an_edit prior next :
  live_delta prior next true.
Proof. unfold live_delta; auto. Qed.

Print Assumptions unaffected_live_edge_inherits_exact_association.
Print Assumptions pending_live_body_is_always_an_edit.
