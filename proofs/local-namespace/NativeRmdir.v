(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Bool Arith List Lia.
Import ListNotations.

(* Empty child and unique incoming edge are observations of the admitted
   namespace. Layered storage verifies the exact successor before sealing. *)
Record directory := { name : nat; children : list nat; links : nat }.
Record state := { names : list nat; allocated : list nat; parent_links : nat }.
Definition removable prior child :=
  existsb (Nat.eqb (name child)) (names prior) &&
  match children child with [] => Nat.eqb (links child) 2 | _ => false end.
Definition retire prior child :=
  {| names := remove Nat.eq_dec (name child) (names prior);
     allocated := remove Nat.eq_dec (name child) (allocated prior);
     parent_links := pred (parent_links prior) |}.
Definition observed sealed prior child :=
  if sealed && removable prior child then retire prior child else prior.
Definition handle (child : directory) := {| name := name child; children := []; links := 0 |}.

Theorem unsealed_never_removes sealed_before child : observed false sealed_before child = sealed_before.
Proof. reflexivity. Qed.

Theorem nonempty_never_removes sealed before child :
  children child <> [] -> observed sealed before child = before.
Proof.
  unfold observed, removable. destruct child as [n c l]; simpl.
  destruct c; [tauto|]. intros _. now destruct sealed, (existsb (Nat.eqb n) (names before)).
Qed.

Theorem exact_rmdir before child other :
  removable before child = true -> other <> name child ->
  ~ In (name child) (names (observed true before child)) /\
  ~ In (name child) (allocated (observed true before child)) /\
  (In other (names (observed true before child)) <-> In other (names before)) /\
  parent_links (observed true before child) = pred (parent_links before).
Proof.
  intros R O. unfold observed. simpl. rewrite R. simpl.
  repeat split; try reflexivity; try apply remove_In.
  - apply in_remove.
  - intros H. apply in_in_remove; auto.
Qed.

Theorem held_directory_retains_identity child :
  name (handle child) = name child /\ links (handle child) = 0 /\ children (handle child) = [].
Proof. repeat split. Qed.

Print Assumptions unsealed_never_removes.
Print Assumptions nonempty_never_removes.
Print Assumptions exact_rmdir.
Print Assumptions held_directory_retains_identity.
