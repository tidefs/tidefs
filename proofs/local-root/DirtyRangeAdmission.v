(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

Definition Range := (nat * nat)%type.
Definition starts_by finish (r : Range) := fst r <=? finish.
Definition touches start finish (r : Range) := starts_by finish r && (start <=? snd r).

(* Map entries are in descending start order. Disjoint ordered ranges have
   descending ends as well. A map predecessor is the first matching entry
   in this abstract order; the implementation need not scan the list. *)
Inductive descending_ends : list Range -> Prop :=
| empty : descending_ends []
| cons : forall head tail,
    Forall (fun r => snd r <= snd head) tail ->
    descending_ends tail -> descending_ends (head :: tail).

Definition predecessor_touches start finish ranges :=
  match find (starts_by finish) ranges with
  | Some r => start <=? snd r
  | None => false
  end.

Theorem predecessor_preserves_join ranges start finish :
  descending_ends ranges ->
  predecessor_touches start finish ranges = existsb (touches start finish) ranges.
Proof.
  intro Ordered. induction Ordered as [|head tail Ends Ordered IH]; [reflexivity|].
  unfold predecessor_touches at 1. cbn. unfold touches at 1.
  destruct (starts_by finish head); cbn; [|exact IH].
  destruct (start <=? snd head) eqn:Bound; [reflexivity|].
  apply Nat.leb_gt in Bound.
  symmetry. apply Bool.not_true_is_false. intro SomeJoin.
  apply existsb_exists in SomeJoin. destruct SomeJoin as [r [Member Touch]].
  apply Forall_forall with (x := r) in Ends; [|exact Member].
  unfold touches in Touch. apply andb_true_iff in Touch. destruct Touch as [_ E].
  apply Nat.leb_le in E. lia.
Qed.

Definition charge has_permit joins := if has_permit && joins then 0 else 1.

Theorem predecessor_preserves_dirty_op_charge ranges start finish has_permit :
  descending_ends ranges ->
  charge has_permit (predecessor_touches start finish ranges) =
  charge has_permit (existsb (touches start finish) ranges).
Proof. intro H. now rewrite predecessor_preserves_join. Qed.

Print Assumptions predecessor_preserves_join.
Print Assumptions predecessor_preserves_dirty_op_charge.

Module UndoPermit.
(* A permit belongs to one inode in a single group. On rollback retain
   its conservative upper bound while the prior buffer is still visible.
   On successful selection the younger group's permits are not in the cut. *)
Definition refund (restored : bool) (paid : nat) := if restored then 0 else paid.
Lemma surviving_buffer_covered old paid : old <= paid -> old <= paid - refund true paid.
Proof. unfold refund. lia. Qed.
Lemma refund_exact others paid : others + paid - refund false paid = others.
Proof. unfold refund. lia. Qed.
(* IDs follow a nondecreasing logical clock and expansion preserves the
   first admission tick. Removing a subset leaves the first survivor oldest. *)
Lemma next_oldest tick later : Forall (Nat.le tick) later ->
  fold_right Nat.min tick later = tick.
Proof. intro H. induction H; [reflexivity|]. simpl. now rewrite IHForall, Nat.min_r. Qed.
Print Assumptions surviving_buffer_covered.
Print Assumptions refund_exact.
Print Assumptions next_oldest.
End UndoPermit.
