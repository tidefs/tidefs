(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool.Bool.

(* One Pool and one complete prior allocation, with its exact member and
   half-open byte range. The first reuse witness exercises the same range,
   not a neighbouring free extent or a scalar capacity estimate. *)
Record span := Span { member : nat; offset : nat; length : nat }.
Record allocation := Allocation { geometry : span; birth : nat }.
Definition span_eq (a b : span) : {a = b} + {a <> b}.
Proof. decide equality; apply Nat.eq_dec. Defined.
Definition allocation_eq (a b : allocation) : {a = b} + {a <> b}.
Proof. decide equality; [apply Nat.eq_dec | apply span_eq]. Defined.

Record custody := Custody {
  recovery_edge : bool;
  admission_closed : bool;
  active_io : bool;
}.

(* Coverage of all remaining recovery roots, snapshots and replay, and
   terminal release of readers, providers and trims are owner premises. *)
Definition clear_after_selection (successor_selected : bool) (old : custody) :=
  successor_selected && negb (recovery_edge old) && admission_closed old && negb (active_io old).

Inductive retirement := Queued | Uncertain | Committed (prior : allocation).

(* A durable retirement earns no append credit by itself. A recovering
   allocator can spend this range only after selecting the geometry that
   exposes it and reserving the exact allocation in that geometry. *)
Definition can_reuse selected held old retired (geometry_selected reserved : bool) next :=
  match retired with
  | Committed prior =>
      if allocation_eq old prior then
      if span_eq (geometry old) (geometry next) then
        clear_after_selection selected held && geometry_selected && reserved &&
        (birth old <? birth next)
      else false else false
  | _ => false
  end.

Theorem reuse_requires_exact_retirement_and_fresh_allocation
    selected held old retired installed reserved next :
  can_reuse selected held old retired installed reserved next = true ->
  retired = Committed old /\ geometry next = geometry old /\ birth old < birth next /\
  installed = true /\ reserved = true /\ selected = true /\
  recovery_edge held = false /\ admission_closed held = true /\ active_io held = false.
Proof.
  destruct retired as [| | prior]; try discriminate.
  cbn [can_reuse]. destruct (allocation_eq old prior) as [-> | Different]; [|discriminate].
  destruct (span_eq (geometry prior) (geometry next)) as [Same | Different]; [|discriminate].
  unfold clear_after_selection. repeat rewrite andb_true_iff.
  rewrite Nat.ltb_lt, !negb_true_iff. intuition congruence.
Qed.

Theorem selected_replacement_does_not_spend_queued_retirement held old installed reserved next :
  can_reuse true held old Queued installed reserved next = false.
Proof. reflexivity. Qed.

Theorem uncertain_retirement_does_not_earn_reuse selected held old installed reserved next :
  can_reuse selected held old Uncertain installed reserved next = false.
Proof. reflexivity. Qed.

Theorem committed_retirement_without_allocator_credit_cannot_reuse selected held old installed next :
  can_reuse selected held old (Committed old) installed false next = false.
Proof.
  destruct (can_reuse selected held old (Committed old) installed false next) eqn:E; [|reflexivity].
  apply reuse_requires_exact_retirement_and_fresh_allocation in E. intuition discriminate.
Qed.

Theorem retained_root_or_io_blocks_same_range_reuse selected held old retired installed reserved next :
  recovery_edge held = true \/ active_io held = true ->
  can_reuse selected held old retired installed reserved next = false.
Proof.
  intros Held. destruct (can_reuse selected held old retired installed reserved next) eqn:E; [|reflexivity].
  apply reuse_requires_exact_retirement_and_fresh_allocation in E. intuition congruence.
Qed.

Example predecessor_only_reused_after_fresh_reservation :
  let old := Allocation (Span 1 4 2) 9 in
  let next := Allocation (Span 1 4 2) 10 in
  let drained := Custody false true false in
  can_reuse true drained old (Committed old) false true next = false /\
  can_reuse true drained old (Committed old) true true old = false /\
  can_reuse true drained old (Committed old) true true next = true.
Proof. repeat split; reflexivity. Qed.

(* Test oracle after the replacement is committed and reopened. This does
   not decide which allocation recovery selected. *)
Definition confirms_reuse old expected (reopened : option allocation) :=
  match reopened with
  | Some actual =>
      if allocation_eq actual expected then
        if span_eq (geometry old) (geometry actual) then birth old <? birth actual
        else false
      else false
  | None => false
  end.

Theorem confirmed_reuse_observes_the_expected_fresh_birth_at_the_old_range old expected reopened :
  confirms_reuse old expected reopened = true ->
  reopened = Some expected /\ geometry expected = geometry old /\ birth old < birth expected.
Proof.
  destruct reopened as [actual|]; [|discriminate].
  cbn [confirms_reuse]. destruct (allocation_eq actual expected) as [-> | Different];
    [|discriminate].
  destruct (span_eq (geometry old) (geometry expected)) as [Same | Different];
    [|discriminate].
  rewrite Nat.ltb_lt. auto.
Qed.

Example a_fresh_allocation_somewhere_else_is_not_a_reuse_witness :
  let old := Allocation (Span 1 4 2) 9 in
  let next := Allocation (Span 1 8 2) 10 in
  confirms_reuse old next (Some next) = false.
Proof. reflexivity. Qed.

(* Separate physical overlap from logical retirement. The old location can
   be released either by omission or by selection of a verified relocation.
   Neither is evidence that physical I/O at the old location has finished. *)
Definition span_end s := offset s + length s.

Definition overlaps a b :=
  (member a =? member b) && (0 <? length a) && (0 <? length b) &&
  (offset a <? span_end b) && (offset b <? span_end a).

Definition can_reuse_overlap held (location_released geometry_selected reserved : bool) old next :=
  overlaps (geometry old) (geometry next) && location_released &&
  admission_closed held && negb (active_io held) && geometry_selected &&
  reserved && (birth old <? birth next).

Theorem overlapping_allocation_requires_drained_io held released selected reserved old next :
  can_reuse_overlap held released selected reserved old next = true ->
  active_io held = false /\ released = true /\ selected = true /\ reserved = true.
Proof. unfold can_reuse_overlap. rewrite !andb_true_iff, negb_true_iff. intuition. Qed.

Example logical_omission_does_not_release_a_held_address :
  can_reuse_overlap (Custody false true true) true true true
    (Allocation (Span 1 4 2) 9) (Allocation (Span 1 5 2) 10) = false.
Proof. reflexivity. Qed.

Example verified_relocation_can_release_an_address_still_named_by_a_root :
  can_reuse_overlap (Custody true true false) true true true
    (Allocation (Span 1 4 2) 9) (Allocation (Span 1 5 2) 10) = true.
Proof. reflexivity. Qed.

Print Assumptions overlapping_allocation_requires_drained_io.
