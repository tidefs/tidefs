(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* The left-out mechanics (individual point edits and selector ordering)
   are the same as for the two-grant cut. Charge the worst case, including
   one retirement fold per grant. A body ID denotes a distinct inode. *)
Section Cut.
Variable limit available : nat.
Definition charge mkdir (bodies : list nat) :=
  20 + (if mkdir : bool then 22 else 0) + length bodies * 64.
Definition pages mkdir (edits : list nat) :=
  (if mkdir : bool then 22 else 1) + fold_right Nat.add 0 edits.
Inductive Phase := Open | Sealed | Selected | Fenced.
Record State := state { phase : Phase; name : bool; bodies : list nat }.
Inductive Step : State -> State -> Prop :=
| reserve_name bs : charge true bs <= available ->
    Step (state Open false bs) (state Open true bs)
| reserve_body n bs b : length bs < limit -> ~ In b bs ->
    charge n (b :: bs) <= available ->
    Step (state Open n bs) (state Open n (b :: bs))
| barrier n bs : Step (state Open n bs) (state Sealed n bs)
| select n bs : Step (state Sealed n bs) (state Selected n bs)
| fence n bs : Step (state Sealed n bs) (state Fenced n bs).
Definition valid s := length (bodies s) <= limit /\
  NoDup (bodies s) /\ charge (name s) (bodies s) <= available.

Theorem no_overcommit old next : valid old -> Step old next -> valid next.
Proof.
  unfold valid; intros [Width [Distinct Credit]] Move.
  destruct Move; cbn in *; repeat split; try assumption; try lia.
  now constructor.
Qed.

Theorem seal_does_not_wait_for_width n bs :
  Step (state Open n bs) (state Sealed n bs).
Proof. constructor. Qed.

Theorem seal_freezes_the_grant_set old next : phase old = Sealed ->
  Step old next -> (name next, bodies next) = (name old, bodies old).
Proof. intros P Move; destruct Move; cbn in *; congruence. Qed.

Lemma charged_edits edits : Forall (fun n => n <= 63) edits ->
  fold_right Nat.add 0 edits <= length edits * 63.
Proof. induction 1; simpl; lia. Qed.

Theorem funded_cut_keeps_floor s edits : valid s ->
  length edits = length (bodies s) -> Forall (fun n => n <= 63) edits ->
  19 + pages (name s) edits <= available.
Proof.
  intros [_ [_ Credit]] Length Costs. apply charged_edits in Costs.
  unfold pages, charge in *. destruct (name s); lia.
Qed.

(* Exact per-body verification is a conjunction, not a quorum. One
   failed body anywhere in a selected cut forbids exposing either view. *)
Definition recover (normal metadata : bool) (verified : list bool) :=
  if normal then if metadata && forallb id verified then Some true else None
  else Some false.

Theorem witness_only metadata verified : recover false metadata verified = Some false.
Proof. reflexivity. Qed.
Theorem selected_exact metadata verified : recover true metadata verified = Some true ->
  metadata = true /\ Forall (fun x => x = true) verified.
Proof.
  unfold recover. destruct metadata; simpl; try discriminate.
  destruct (forallb id verified) eqn:OK; try discriminate.
  intros _. split; [reflexivity|]. apply Forall_forall; intros b InB.
  now apply (proj1 (forallb_forall id verified) OK b InB).
Qed.
End Cut.
