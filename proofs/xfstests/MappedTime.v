(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import PeanoNat Bool.
Local Open Scope bool_scope.

(* generic/080: observe mtime and ctime in integral seconds, on the same
   file in quiescent phases. A mapped read is not a data modification.
   These are constraints on observations, not a model of the kernel clock. *)
Record file_view := View {
  identity : nat; size : nat; mtime : nat; ctime : nat; image : nat
}.
Definition same_file a b := (identity a =? identity b) && (size a =? size b).
Definition same_times a b := (mtime a =? mtime b) && (ctime a =? ctime b).
Definition same_image a b := image a =? image b.

Definition eligibility mapped a after_read after :=
  (image a =? 1) &&
  (if mapped : bool then
    same_file a after_read && same_times a after_read && same_image a after_read &&
    same_file a after && (mtime a <? mtime after) && (ctime a <? ctime after) &&
    (image after =? 2)
  else same_file a after && same_times a after && same_image a after).

Theorem admitted_read_does_not_modify a r b : eligibility true a r b = true ->
  identity a = identity r /\ size a = size r /\ mtime a = mtime r /\ ctime a = ctime r /\ image a = image r.
Proof. unfold eligibility, same_file, same_times, same_image; simpl; rewrite !andb_true_iff, !Nat.eqb_eq; tauto. Qed.

Theorem admitted_write_advances_both a r b : eligibility true a r b = true ->
  identity a = identity b /\ size a = size b /\ mtime a < mtime b /\ ctime a < ctime b /\ image b = 2.
Proof. unfold eligibility, same_file, same_times, same_image; simpl;
  rewrite !andb_true_iff, !Nat.eqb_eq, !Nat.ltb_lt; tauto. Qed.

Theorem refused_mapping_unchanged a r b : eligibility false a r b = true -> b = a.
Proof.
  destruct a, b. unfold eligibility, same_file, same_times, same_image. simpl.
  rewrite !andb_true_iff, !Nat.eqb_eq. intros [_ [[[I S] [M C]] B]]. now subst.
Qed.
