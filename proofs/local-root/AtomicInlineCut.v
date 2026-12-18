(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool.Bool.

(* One position in an already authorized window. Empty authenticates the
   exact current binding, not zero bytes, an old window or a read failure.
   Exact authenticates the entire record at that binding. OtherErr is not
   a localized erasure. Finish is provisional until the rest of the scan
   excludes a gap and confirms the position was not independently required. *)
Inductive copy := Empty | Erased | Exact (record : nat) | OtherErr.
Inductive decision := Finish | Stage (record : nat) | Refuse.

Definition recover a b :=
  match a, b with
  | Empty, Empty => Finish
  | Exact x, Exact y => if Nat.eqb x y then Stage x else Refuse
  | Exact x, (Empty | Erased) | (Empty | Erased), Exact x => Stage x
  | _, _ => Refuse
  end.

(* The two whole-image replacements need not commit together. Before a
   successful receipt, each can keep its exact empty or install the same
   complete record. This hypothesis excludes tears on interruption, not
   subsequent erasure of a stabilized record. *)
Definition untorn_copy record (landed : bool) :=
  if landed then Exact record else Empty.

Theorem untouched_or_complete_copy_recovers record left right :
  recover (untorn_copy record left) (untorn_copy record right) =
    if left || right then Stage record else Finish.
Proof. now destruct left, right; simpl; rewrite ?Nat.eqb_refl. Qed.

Definition after_receipt record (lost : bool) :=
  if lost then Erased else Exact record.

Theorem acknowledged_pair_never_finishes_at_predecessor record left right :
  recover (after_receipt record left) (after_receipt record right) =
    if left && right then Refuse else Stage record.
Proof. now destruct left, right; simpl; rewrite ?Nat.eqb_refl. Qed.

(* The same observation can result from a tear of either unacknowledged
   append or loss of both acknowledged copies. Without another observation
   no reader can make the first case a successful reopen of the predecessor
   while guarding the second case against silent rollback. *)
Theorem two_pre_reply_tears_match_post_receipt_loss (choose : copy -> copy -> decision) record :
  choose Erased Erased = Finish ->
  choose (after_receipt record true) (after_receipt record true) <> Refuse.
Proof. simpl. now intros ->. Qed.

(* Even an authentic Empty is not evidence that a torn mate was never
   acknowledged if the lower device can restore old bytes at this binding
   and erase the other copy. Epoch checks alone cannot reject that Empty. *)
Theorem torn_copy_and_empty_cannot_prove_no_receipt
    (choose : copy -> copy -> decision) record :
  choose Erased Empty = Finish ->
  choose (after_receipt record true) Empty <> Refuse.
Proof. simpl. now intros ->. Qed.

Theorem conservative_reader_rejects_ambiguous_pairs :
  recover Erased Empty = Refuse /\ recover Empty Erased = Refuse /\
  recover Erased Erased = Refuse.
Proof. repeat split. Qed.

(* Whole-image atomic replacement alone still permits both authenticated
   empties to reappear after acknowledgement on a rolling-back device. *)
Theorem authentic_empty_rollback_is_indistinguishable
    (choose : copy -> copy -> decision) :
  choose Empty Empty = Finish -> choose Empty Empty <> Refuse.
Proof. now intros ->. Qed.

Theorem arbitrary_io_error_does_not_authorize_replay a :
  recover OtherErr a = Refuse /\ recover a OtherErr = Refuse.
Proof. destruct a; now split. Qed.

Theorem conflicting_exact_records_refuse x y :
  x <> y -> recover (Exact x) (Exact y) = Refuse.
Proof. intro different. apply Nat.eqb_neq in different. simpl. now rewrite different. Qed.

Print Assumptions untouched_or_complete_copy_recovers.
Print Assumptions acknowledged_pair_never_finishes_at_predecessor.
Print Assumptions two_pre_reply_tears_match_post_receipt_loss.
Print Assumptions torn_copy_and_empty_cannot_prove_no_receipt.
Print Assumptions conservative_reader_rejects_ambiguous_pairs.
Print Assumptions authentic_empty_rollback_is_indistinguishable.
Print Assumptions arbitrary_io_error_does_not_authorize_replay.
Print Assumptions conflicting_exact_records_refuse.
