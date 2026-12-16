(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List.
Import ListNotations.

(* Only the scheduling decision. Ready means the owner has collected a
   preparation, not that it has admitted, sealed, or selected any bytes.
   The caller still verifies identity, eligibility and credit. Already
   admitted work takes the existing owner path; it is not a new pair. *)
Inductive state := Preparing | Ready | AwaitSync.
Inductive dispatch := Wait | Single | Pair.

Definition choose (order : list state) (pair_enabled : bool) : dispatch :=
  match order with
  | Ready :: Ready :: _ => if pair_enabled then Pair else Single
  | Ready :: _ => Single
  | _ => Wait
  end.

Theorem one_ready_needs_no_peer pair_enabled :
  choose [Ready] pair_enabled = Single.
Proof. reflexivity. Qed.

Theorem ready_head_does_not_wait_for_pending_tail pair_enabled rest :
  choose (Ready :: Preparing :: rest) pair_enabled = Single.
Proof. reflexivity. Qed.

Theorem prepared_tail_does_not_pass_pending_head pair_enabled rest :
  choose (Preparing :: Ready :: rest) pair_enabled = Wait.
Proof. reflexivity. Qed.

Theorem pair_needs_contiguous_ready_rows order pair_enabled :
  choose order pair_enabled = Pair ->
  pair_enabled = true /\ exists rest, order = Ready :: Ready :: rest.
Proof.
  destruct order as [|head order]; [discriminate|].
  destruct head; try discriminate.
  destruct order as [|tail order]; [discriminate|].
  destruct tail; try discriminate.
  destruct pair_enabled; [|discriminate].
  intros _. split; [reflexivity|now exists order].
Qed.

Print Assumptions one_ready_needs_no_peer.
Print Assumptions ready_head_does_not_wait_for_pending_tail.
Print Assumptions prepared_tail_does_not_pass_pending_head.
Print Assumptions pair_needs_contiguous_ready_rows.
