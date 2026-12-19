(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia.

(* One Pool owner; widths are grains, not byte offsets. Each parked edit
   has one future post. [free] excludes live/retained allocator rows but
   includes unselected posted destinations. The proof assumes one grain
   per new body, separate fixed metadata banks, and no competing allocator
   outside this owner. Runtime also checks job and generation ceilings. *)
Definition funded (free posted left right : nat) := posted + left + right <= free.
Definition offer (free posted peer width : nat) : bool :=
  posted + peer + width <=? free.

Theorem admitted_preserves_peer_charge free posted peer width :
  offer free posted peer width = true -> funded free posted width peer.
Proof. unfold offer, funded. intros H. apply Nat.leb_le in H. lia. Qed.

Theorem post_fits_and_preserves_charge free posted left right :
  funded free posted left right ->
  left <= free - posted /\ funded free (posted + left) 0 right.
Proof. unfold funded. lia. Qed.

Theorem collect_keeps_other_turn_payable free other_posted selected left right retired :
  funded free (other_posted + selected) left right ->
  funded (free - selected + retired) other_posted left right.
Proof. unfold funded. lia. Qed.

(* An exact revision is not replaced after freezing. Cold recovery is an
   assumed input from the publisher, not a result of this arithmetic. *)
Definition covered (requested selected : option nat) : bool :=
  match requested, selected with
  | Some request, Some selection => request =? selection
  | _, _ => false
  end.

Theorem no_dirty_success_from_old_or_missing_selection request selection :
  covered (Some request) selection = true -> selection = Some request.
Proof.
  destruct selection as [version|]; simpl; try discriminate.
  intro H. apply Nat.eqb_eq in H. congruence.
Qed.

Print Assumptions admitted_preserves_peer_charge.
Print Assumptions post_fits_and_preserves_charge.
Print Assumptions collect_keeps_other_turn_payable.
Print Assumptions no_dirty_success_from_old_or_missing_selection.
