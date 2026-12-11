(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Arith.PeanoNat Lia.
(* A native row stores bytes at (index, offset), and every absent row
   reads as zero. Only the empty map may choose a new grain. *)
Definition read_at (rows : nat -> nat -> option nat) grain pos :=
  match rows (pos / grain) (pos mod grain) with Some b => b | None => 0 end.
Theorem empty_regrain old new pos :
  read_at (fun _ _ => None) old pos = read_at (fun _ _ => None) new pos.
Proof. reflexivity. Qed.
Theorem native_byte_position grain pos : grain <> 0 ->
  (pos / grain) * grain + pos mod grain = pos.
Proof. intros H. rewrite Nat.mul_comm. symmetry. apply Nat.div_mod; assumption. Qed.
(* All quantities below are framed member bytes, not logical bytes. *)
Theorem paid_conversion_leaves_peer width stop reserve writer peer :
  stop + reserve + writer + peer <= width ->
  peer <= width - stop - reserve - writer.
Proof. lia. Qed.

(* Finite content capacity charges an allocated row once at its native
   width, including a partial final row. A hole allocates no row. *)
Fixpoint occupied_charge (grain : nat) (rows : nat) :=
  match rows with 0 => 0 | S n => grain + occupied_charge grain n end.
Theorem split_native_charge grain factor rows :
  occupied_charge (factor * grain) rows = occupied_charge grain (rows * factor).
Proof.
  assert (charge : forall g n, occupied_charge g n = n * g).
  { intros g n; induction n; simpl; lia. }
  rewrite !charge. apply Nat.mul_assoc.
Qed.
