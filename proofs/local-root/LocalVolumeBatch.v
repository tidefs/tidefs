(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool.
Import ListNotations.

(* Logical view of a fixed-height immutable map. A leaf delta is either a
   new reference or a deletion. A missing delta preserves the old binding. *)
Section Overlay.
Context {Slot Ref : Type}.
Variable equal_slot : Slot -> Slot -> bool.
Hypothesis equal_slot_spec : forall a b, equal_slot a b = true <-> a = b.
Variable old : Slot -> option Ref.
Definition Delta := (Slot * option Ref)%type.
Definition apply (view : Slot -> option Ref) (delta : Delta) slot :=
  if equal_slot slot (fst delta) then snd delta else view slot.
Fixpoint batch (changes : list Delta) slot :=
  match changes with
  | [] => old slot
  | delta :: rest =>
      if equal_slot slot (fst delta) then snd delta else batch rest slot
  end.

Theorem one_batch_matches_sequential changes slot :
  batch changes slot = fold_right (fun d view => apply view d) old changes slot.
Proof.
  induction changes as [|d rest IH]; simpl; auto.
  unfold apply. now destruct (equal_slot slot (fst d)).
Qed.

Theorem disjoint_slot_retains_reference changes slot :
  Forall (fun d => fst d <> slot) changes -> batch changes slot = old slot.
Proof.
  intro H. induction H as [|d rest Nd All IH]; simpl; auto.
  destruct (equal_slot slot (fst d)) eqn:E; auto.
  apply equal_slot_spec in E. symmetry in E. contradiction.
Qed.
End Overlay.

(* The Pool batch verifies dependencies before publication begins. An uncertain
   write ends this owner; recovery may select either complete root, never the
   new root over failed preparation. Device barriers are assumed, not proved. *)
Inductive preparation := PrepareFailed | Prepared.
Inductive root_effect := RootFailed | RootUnknown | RootDurable.
Inductive step := RetainOld | Fence | Acknowledge.
Definition complete prepare publish :=
  match prepare, publish with
  | PrepareFailed, _ => RetainOld
  | Prepared, RootFailed => RetainOld
  | Prepared, RootUnknown => Fence
  | Prepared, RootDurable => Acknowledge
  end.
Theorem ack_requires_both prepare publish :
  complete prepare publish = Acknowledge ->
  prepare = Prepared /\ publish = RootDurable.
Proof. destruct prepare, publish; discriminate || auto. Qed.
Theorem uncertain_publication_fences : complete Prepared RootUnknown = Fence.
Proof. reflexivity. Qed.
