(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool.

(* Inputs describe the exact checked append and the existing selector.
   No relationship between a device flush and these facts is assumed. *)
Definition seal (readback : bool) (planned seen : nat) : bool :=
  readback && Nat.eqb planned seen.
Definition open_successor (verified selected : bool) := verified && selected.

Theorem visible_prefix_was_checked readback planned seen selected :
  open_successor (seal readback planned seen) selected = true ->
  readback = true /\ planned = seen /\ selected = true.
Proof.
  unfold open_successor, seal.
  intros H. apply andb_true_iff in H as [S C].
  apply andb_true_iff in S as [R B].
  apply Nat.eqb_eq in B. auto.
Qed.

Theorem seal_does_not_select readback planned seen :
  open_successor (seal readback planned seen) false = false.
Proof. unfold open_successor. apply andb_false_r. Qed.

(* The owner lends a debit-only balance to the builder, then the seal
   must pay from the remainder. The bound is in independent units:
   apply it to request count and framed bytes. *)
From Stdlib Require Import Lia.
Definition debit (available cost : nat) : option nat :=
  if cost <=? available then Some (available - cost) else None.
Definition admit_prefix (available verify_cost seal_cost : nat) : option nat :=
  match debit available verify_cost with
  | None => None
  | Some rest => debit rest seal_cost
  end.

Theorem one_balance_covers_checks_and_seal available checks issue rest :
  admit_prefix available checks issue = Some rest ->
  available = checks + issue + rest.
Proof.
  unfold admit_prefix, debit.
  destruct (checks <=? available) eqn:C; try discriminate.
  destruct (issue <=? available - checks) eqn:I; try discriminate.
  apply Nat.leb_le in C, I. intros H. inversion H. lia.
Qed.

Corollary short_balance_has_no_seal available checks issue :
  available < checks + issue -> admit_prefix available checks issue = None.
Proof.
  intros Small. destruct (admit_prefix available checks issue) eqn:A; auto.
  apply one_balance_covers_checks_and_seal in A. lia.
Qed.

Print Assumptions one_balance_covers_checks_and_seal.
Print Assumptions short_balance_has_no_seal.
