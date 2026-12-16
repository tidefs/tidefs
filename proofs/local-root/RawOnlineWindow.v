(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* The selected layout changes only after both read-back selector writes.
   The range and retained lifetimes have already passed the checkpoint
   disjointness and retirement gates. This model does not cover I/O. *)
Inductive publication := Refused | Uncertain | Verified.
Definition selectable_credit (p : publication) (old new : nat) : nat :=
  match p with Refused => old | Uncertain => 0 | Verified => new end.
Definition enough (old new : nat) := Nat.leb old new.
Definition offered p old new :=
  if enough old new then selectable_credit p old new else selectable_credit Refused old new.

Theorem no_space_is_not_advertised_before_verified_commit p old new :
  p <> Verified -> offered p old new <= old.
Proof. unfold offered. destruct (enough old new); destruct p; simpl; lia || congruence. Qed.

Theorem attempted_cleaning_never_reduces_credit old new :
  old <= offered Verified old new.
Proof. unfold offered, enough. destruct (old <=? new) eqn:E; [now apply Nat.leb_le in E|apply Nat.le_refl]. Qed.

(* An idle repack is offered only for a material improvement and keeps the
   exact existing reserve. Placement and pinned lifetimes are discharged by
   RawCheckpointWindow and RawRelocationStaging, not by this byte test. *)
Definition consolidate (p : publication) (hold old new gain reserve : nat) :=
  if (hold =? 0) && (0 <? gain) && (old + gain <=? new)
  then selectable_credit p (old - reserve) (new - reserve)
  else old - reserve.

Theorem idle_repack_does_not_spend_held_credit p hold old new gain reserve :
  hold <> 0 -> consolidate p hold old new gain reserve = old - reserve.
Proof. intro H. unfold consolidate. apply Nat.eqb_neq in H. now rewrite H. Qed.

Theorem idle_repack_cannot_grant_before_verified_selection p hold old new gain reserve :
  p <> Verified -> consolidate p hold old new gain reserve <= old - reserve.
Proof.
  intro H. unfold consolidate. destruct (_ && _ && _); destruct p; simpl; lia || congruence.
Qed.

Theorem idle_repack_keeps_reserve_and_gains old new gain reserve :
  reserve <= old -> 0 < gain -> old + gain <= new ->
  old - reserve + gain <= consolidate Verified 0 old new gain reserve.
Proof.
  intros R G N. unfold consolidate. simpl Nat.eqb.
  rewrite andb_true_l, (proj2 (Nat.ltb_lt _ _) G), (proj2 (Nat.leb_le _ _) N).
  simpl. lia.
Qed.
Print Assumptions idle_repack_does_not_spend_held_credit.
Print Assumptions idle_repack_cannot_grant_before_verified_selection.
Print Assumptions idle_repack_keeps_reserve_and_gains.

(* The durable discard is only an idle scheduling hint. A refused edit's
   append claim is retried against the resulting selected layout, not paid
   out of the prospective omission. An uncertain selector fences the retry.
   Authentication of the omitted keys and physical I/O remain external. *)
Definition retry_append (p : publication) (hold old new reserve claim : nat) : bool :=
  match p with
  | Uncertain => false
  | _ => reserve + hold + claim <=? selectable_credit p old new
  end.

Theorem unselected_retirement_cannot_pay_refused_claim p hold old new reserve claim :
  p <> Verified -> old < reserve + hold + claim ->
  retry_append p hold old new reserve claim = false.
Proof.
  intros NotSelected RefusedOld. destruct p; simpl.
  - now apply Nat.leb_gt.
  - reflexivity.
  - contradiction.
Qed.

Theorem selected_retirement_retries_with_same_reserve hold old new reserve claim :
  retry_append Verified hold old new reserve claim = true <->
  reserve + hold + claim <= new.
Proof. simpl. apply Nat.leb_le. Qed.
Print Assumptions unselected_retirement_cannot_pay_refused_claim.
Print Assumptions selected_retirement_retries_with_same_reserve.

(* The member limit bounds every candidate window. If the required gain
   cannot fit under that limit, no placement search can meet the floor. *)
Theorem idle_repack_headroom_necessary limit old new gain :
  new <= limit -> old + gain <= new -> gain <= limit - old.
Proof. lia. Qed.
Print Assumptions idle_repack_headroom_necessary.

(* A final bounded repack can require only one allocation quantum,
   without making a prepared range spendable or waiving the reserve. *)
Theorem final_repack_keeps_old_credit_until_selected old new quantum reserve :
  consolidate Refused 0 old new quantum reserve = old - reserve.
Proof. unfold consolidate. destruct (_ && _ && _); reflexivity. Qed.

Theorem final_repack_rejects_non_growing_successor old new quantum reserve :
  0 < quantum -> new <= old ->
  consolidate Verified 0 old new quantum reserve = old - reserve.
Proof.
  intros Positive NoGain. unfold consolidate. simpl Nat.eqb.
  destruct (0 <? quantum); simpl; try reflexivity.
  assert (old + quantum <=? new = false) by (apply Nat.leb_gt; lia).
  now rewrite H.
Qed.
Print Assumptions final_repack_keeps_old_credit_until_selected.
Print Assumptions final_repack_rejects_non_growing_successor.
