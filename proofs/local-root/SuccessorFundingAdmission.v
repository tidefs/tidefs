(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

Inductive decision := Admit | Defer | Invalid.
Definition funding (identity unpinned floor_live : bool) (price limit : nat) :=
  if identity then
    if unpinned && floor_live && (price <=? limit) then Admit else Defer
  else Invalid.
Definition edit_debit d (old replacement : nat) :=
  match d with Admit => replacement | Defer | Invalid => old end.

Theorem no_resize_on_refusal i p f price limit old replacement :
  funding i p f price limit <> Admit ->
  edit_debit (funding i p f price limit) old replacement = old.
Proof. unfold edit_debit; destruct (funding i p f price limit); congruence. Qed.

Theorem changed_floor_is_not_corruption pinned price limit :
  funding true pinned false price limit = Defer.
Proof. unfold funding. destruct pinned; reflexivity. Qed.

Theorem stale_identity_is_not_a_deferral p f price limit :
  funding false p f price limit = Invalid.
Proof. reflexivity. Qed.

Module VolumeSibling.
From Stdlib Require Import Arith Bool Lia.
Definition open_edit (import_ok private live_selector : bool) (free peers floor root draw : nat) :=
  import_ok && private && live_selector && (peers + floor + root + draw <=? free).
Theorem conserved i p s free peers floor root draw :
  open_edit i p s free peers floor root draw = true ->
  peers + floor + root + draw <= free.
Proof. unfold open_edit. rewrite andb_true_iff. intros [_ H]. now apply Nat.leb_le. Qed.
Theorem no_missing_leaf i s free peers floor root draw :
  open_edit i false s free peers floor root draw = false.
Proof. now destruct i. Qed.
Theorem owner_required p s free peers floor root draw :
  open_edit false p s free peers floor root draw = false.
Proof. reflexivity. Qed.
Theorem private_edit_possible : open_edit true true true 10 4 2 1 3 = true.
Proof. reflexivity. Qed.
Print Assumptions conserved.
Print Assumptions no_missing_leaf.
Print Assumptions owner_required.
Print Assumptions private_edit_possible.
End VolumeSibling.

(* The sibling ticket buys a specific overwrite, never a generic
   filesystem mutation or an edit that requires a committed volume read.
   Rechecking the same authority at reservation must allow zero growth. *)
Module PrivateReservation.
Inductive request := Overwrite (inode dirty credit : nat) | Change | Leaf (private : bool).
Definition permit (bound : nat) (live : bool) (r : request) :=
  if live then match r with
  | Overwrite i d c => (i =? bound) && (d =? c)
  | Change => false
  | Leaf private => private
  end else false.
Theorem constrained n live i d c : permit n live (Overwrite i d c) = true <->
  live = true /\ i = n /\ d = c.
Proof.
  destruct live; simpl; [rewrite andb_true_iff, !Nat.eqb_eq; tauto | intuition discriminate].
Qed.
Theorem no_escalation n live :
  permit n live Change = false /\ permit n live (Leaf false) = false.
Proof. destruct live; split; reflexivity. Qed.
Print Assumptions constrained.
Print Assumptions no_escalation.
End PrivateReservation.

Module MixedSuccessors.
(* A volume can require more conversion workspace than a file writer.
   A probe must account for both already funded and proposed owners. *)
Definition floor (stored incoming : bool) (file volume : nat) :=
  if stored || incoming then Nat.max file volume else file.
Definition fits (stored incoming : bool) (file volume peer next free : nat) :=
  peer + next + floor stored incoming file volume <= free.

Theorem order_independent f v a b n :
  fits true false f v a b n <-> fits false true f v b a n.
Proof. unfold fits, floor. rewrite (Nat.add_comm a b). reflexivity. Qed.

Theorem held_conversion f v a b n :
  fits true false f v a b n -> a + b + v <= n.
Proof.
  unfold fits. intro H. eapply Nat.le_trans; [|exact H].
  apply Nat.add_le_mono_l. exact (Nat.le_max_r f v).
Qed.
Theorem no_live_volume f v : floor false false f v = f.
Proof. reflexivity. Qed.
Print Assumptions order_independent.
Print Assumptions held_conversion.
Print Assumptions no_live_volume.
End MixedSuccessors.


Module SharedSelectorResidual.
From Coq Require Import Arith Bool Lia.
(* Immutable volume seal, repriced live peers. The additional charge can
   permit private buffering but cannot increase the old placement budget. *)
Definition accepts (held physical private : nat) := held <= physical \/ held <= private.
Definition moves (held physical : nat) := held <= physical.
Theorem old_protection held physical private : moves held physical -> accepts held physical private.
Proof. unfold moves, accepts. intuition. Qed.
Theorem private_does_not_place held physical private :
  physical < held -> held <= private -> accepts held physical private /\ ~moves held physical.
Proof. unfold moves, accepts. lia. Qed.
Theorem no_second_debit seal floor peers proposed post limit :
  seal + floor + peers + proposed <= limit -> post <= proposed ->
  seal + floor + peers + post <= limit.
Proof. lia. Qed.
Theorem loss_of_charge_safe old physical private next :
  accepts old physical private -> next <= old -> accepts next physical private.
Proof. unfold accepts. lia. Qed.
Print Assumptions old_protection.
Print Assumptions private_does_not_place.
Print Assumptions no_second_debit.
Print Assumptions loss_of_charge_safe.
End SharedSelectorResidual.
