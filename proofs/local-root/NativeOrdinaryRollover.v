(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith List Lia.
Require Import RawCheckpointWindow RawCheckpointActivation.

(* The first native rollover preserves all represented record births. The
   checkpoint does not change the selected placement receipt or next birth.
   The executable checks must establish exact inventory equality, lower I/O
   durability, and continuous exclusive custody; this model assumes them. *)
Record authority := {
  receipt_birth : nat;
  next_birth : nat;
  records : list nat;
}.
Record owner := { epoch : nat; current : authority }.

Definition roll (s : owner) (f : cut) (verified_pair : bool) :=
  match f, verified_pair with
  | BothCopies, true => Some {| epoch := S (epoch s); current := current s |}
  | _, _ => None
  end.

Theorem native_rollover_preserves_every_selected_birth s f pair later :
  roll s f pair = Some later ->
  current later = current s /\ epoch later = S (epoch s).
Proof. destruct f, pair; simpl; intros E; try discriminate. inversion E. auto. Qed.

Theorem native_cannot_append_in_a_window_with_one_new_selector s pair :
  roll s FirstCopy pair = None.
Proof. destruct pair; reflexivity. Qed.

Theorem native_rollover_requires_final_exact_pair s a b later :
  roll s BothCopies (andb a b) = Some later -> a = true /\ b = true.
Proof. destruct a,b; simpl; intros E; try discriminate; auto. Qed.

(* The initial zero stop is staged only in predecessor-free space. It is
   needed by native admission, which requires an exact clean stop rather
   than accepting an arbitrary bad header as a useful crash prefix. *)
Theorem stage_native_zero_never_consumes_predecessor held stop x :
  avoids held stop -> covers stop x ->
  ~ exists old, In old held /\ covers old x.
Proof. exact (reserve_preserves_predecessor held stop x). Qed.

Theorem earlier_epoch_cannot_extend_native_successor s f pair later n :
  roll s f pair = Some later ->
  ~ replayable (epoch later) (next_birth (current later)) (epoch s) n.
Proof.
  intros R. apply native_rollover_preserves_every_selected_birth in R as [_ E].
  rewrite E. apply aborted_or_replaced_window_is_not_replayed. lia.
Qed.

Print Assumptions native_rollover_preserves_every_selected_birth.
Print Assumptions native_cannot_append_in_a_window_with_one_new_selector.
Print Assumptions native_rollover_requires_final_exact_pair.
Print Assumptions stage_native_zero_never_consumes_predecessor.
Print Assumptions earlier_epoch_cannot_extend_native_successor.
