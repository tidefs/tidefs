(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

(* This model has already authenticated the input leaf. A key maps to
   its complete row, or to absence; it does not model page packing. *)
Definition leaf := nat -> option nat.
Definition put (l : leaf) (k v : nat) : leaf :=
  fun key => if Nat.eqb key k then Some v else l key.

Definition matches (l : leaf) (k expected : nat) : bool :=
  match l k with Some v => Nat.eqb v expected | None => false end.

Definition vacant (l : leaf) (k : nat) : bool :=
  match l k with Some _ => false | None => true end.

Definition sequential (l : leaf) (old expected retired new live : nat) : option leaf :=
  if matches l old expected then
    let intermediate := put l old retired in
    if vacant intermediate new then Some (put intermediate new live) else None
  else None.

Definition direct (l : leaf) (old expected retired new live : nat) : option leaf :=
  if negb (Nat.eqb new old) && matches l old expected && vacant l new then
    Some (put (put l old retired) new live)
  else None.

Theorem direct_agrees_with_sequential : forall l old expected retired new live,
  direct l old expected retired new live = sequential l old expected retired new live.
Proof.
  intros. unfold direct, sequential, vacant, put.
  destruct (Nat.eqb new old), (matches l old expected), (l new); reflexivity.
Qed.

Theorem other_rows_stay_exact : forall l old expected retired new live result k,
  direct l old expected retired new live = Some result ->
  k <> old -> k <> new -> result k = l k.
Proof.
  unfold direct. intros l old expected retired new live result k H Kold Knew.
  destruct (_ && _ && _) eqn:ok; inversion H; subst. unfold put.
  apply Nat.eqb_neq in Kold, Knew. now rewrite Kold, Knew.
Qed.

Print Assumptions direct_agrees_with_sequential.
Print Assumptions other_rows_stay_exact.
