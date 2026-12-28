(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

(* Sector projections are not disk authority. A group is pointwise free
   only where both the selected facts and its speculative mask permit it. *)
Definition map := nat -> bool.
Definition mask (a b : map) : map := fun x => a x && b x.
Definition inside lo hi x := (lo <=? x) && (x <? hi).
Definition occupy (m : map) lo hi := mask m (fun x => negb (inside lo hi x)).

Lemma reserve_disjoint m lo hi x : inside lo hi x = true -> occupy m lo hi x = false.
Proof. intro H. unfold occupy, mask. now rewrite H, andb_false_r. Qed.
Lemma predecessor_mask_cannot_create_space a b x : mask a b x = true -> a x = true /\ b x = true.
Proof. apply andb_true_iff. Qed.

(* Release applies to the original unselected birth in the same runway.
   A liveness drop of a selected grant does not authorize reuse. *)
Definition give_back owned terminal same_epoch selected :=
  owned && terminal && same_epoch && negb selected.
Theorem selected_drop_not_free owned terminal same : give_back owned terminal same true = false.
Proof. unfold give_back. now rewrite andb_false_r. Qed.
Theorem release_requires_same_grant owned terminal same selected :
  give_back owned terminal same selected = true ->
  owned = true /\ terminal = true /\ same = true /\ selected = false.
Proof. unfold give_back. rewrite !andb_true_iff, negb_true_iff. tauto. Qed.

(* Only the selected projection can omit a birth; retained roots and
   in-flight references continue to block the same address. *)
Definition reusable (both_choices still_reachable live_loan : bool) :=
  both_choices && negb still_reachable && negb live_loan.
Theorem no_early_reuse choice reachable loan : reusable choice reachable loan = true ->
  choice = true /\ reachable = false /\ loan = false.
Proof. unfold reusable. rewrite !andb_true_iff, !negb_true_iff. tauto. Qed.

Print Assumptions reserve_disjoint.
Print Assumptions predecessor_mask_cannot_create_space.
Print Assumptions selected_drop_not_free.
Print Assumptions release_requires_same_grant.
Print Assumptions no_early_reuse.

Module FrozenProjection.
(* predecessor availability is distinct from proposed availability. *)
Definition stage (prior proposed : nat -> bool) (x : nat) := prior x && proposed x.
Definition select (prior next : nat -> bool) (first second : bool) :=
  if first && second then next else prior.
Theorem old_protected prior proposed x : prior x = false -> stage prior proposed x = false.
Proof. unfold stage. intros H. now rewrite H. Qed.
Theorem no_partial_install prior next a b : a && b = false ->
  select prior next a b = prior.
Proof. unfold select. intros H. now rewrite H. Qed.
Theorem install_exact prior next : select prior next true true = next.
Proof. reflexivity. Qed.
Definition released (left right : bool) := negb (left || right).
Theorem packed_neighbor l r : released l r = true -> l = false /\ r = false.
Proof. destruct l, r; simpl; intuition discriminate. Qed.
Print Assumptions old_protected.
Print Assumptions no_partial_install.
Print Assumptions install_exact.
Print Assumptions packed_neighbor.
End FrozenProjection.

Module RetainedBase.
Inductive route := Warm | Detached.
Definition issue (r : route) (admitted : bool) := match r with Warm => true | Detached => admitted end.
Definition ready r admitted paid inherited stop := issue r admitted && paid && inherited && stop.
Theorem same_image a b c : ready Warm true a b c = ready Detached true a b c.
Proof. reflexivity. Qed.
Theorem durable_stop r a b c : ready r a b c false = false.
Proof. unfold ready. now rewrite andb_false_r. Qed.
Theorem lost_turn a b c : ready Detached false a b c = false.
Proof. reflexivity. Qed.
Print Assumptions same_image.
Print Assumptions durable_stop.
Print Assumptions lost_turn.
End RetainedBase.

Module CheckpointPlanning.
(* A scratch sector must have been free before the proposed omissions. *)
Definition scratch prior available unheld replay_free :=
  prior && available && unheld && replay_free.
Theorem nomination_not_authority available held safe :
  scratch false available held safe = false.
Proof. reflexivity. Qed.
Theorem reserved prior available safe : scratch prior available false safe = false.
Proof. unfold scratch. now rewrite andb_false_r. Qed.
Print Assumptions nomination_not_authority.
Print Assumptions reserved.
End CheckpointPlanning.

Module CheckpointSuccessor.
(* An empty fragmented window owes the bounded repack opportunity even
   if moving only the descriptor would advance the current stop. *)
Definition repack_due (empty fragmented narrow : bool) := (empty && fragmented) || narrow.
Theorem descriptor_growth_does_not_skip_repack narrow : repack_due true true narrow = true.
Proof. reflexivity. Qed.

Definition detached (selected held descriptor append : map) :=
  mask selected (fun x => negb (held x || descriptor x || append x)).
Theorem detached_uses_only_free_successor_sectors s h d a x :
  detached s h d a x = true -> s x = true /\ h x = false /\ d x = false /\ a x = false.
Proof. unfold detached, mask. destruct (s x), (h x), (d x), (a x); simpl; intuition congruence. Qed.
Print Assumptions descriptor_growth_does_not_skip_repack.
Print Assumptions detached_uses_only_free_successor_sectors.
End CheckpointSuccessor.

Module CheckpointEdit.
From Stdlib Require Import Arith Bool List.
Definition binding := nat -> option nat.
(* Outer None is unchanged; inner None retires this exact selected row. *)
Definition edit := nat -> option (option nat).
Definition view (base : binding) (change : edit) k :=
  match change k with None => base k | Some row => row end.
Definition settle (base : binding) (change : edit) (both : bool) : binding :=
  if both then view base change else base.
Theorem readback (base : binding) change keys :
  map (settle base change true) keys = map (view base change) keys.
Proof. reflexivity. Qed.
Theorem old_choice (base : binding) change : settle base change false = base.
Proof. reflexivity. Qed.
Theorem unedited base change key both : change key = None ->
  settle base change both key = base key.
Proof. intros E. destruct both; [unfold settle, view; simpl; now rewrite E|reflexivity]. Qed.
Theorem omission base change key : change key = Some None ->
  settle base change true key = None.
Proof. intros E. unfold settle, view. simpl. now rewrite E. Qed.
Print Assumptions readback.
Print Assumptions old_choice.
Print Assumptions unedited.
Print Assumptions omission.
End CheckpointEdit.

Module CheckpointOccupancy.
From Stdlib Require Import Arith Bool Lia.
Definition belongs (planned live rows encoded : nat) :=
  Nat.eqb planned live && Nat.eqb rows encoded.
Theorem exact p l r e : belongs p l r e = true -> p = l /\ r = e.
Proof. unfold belongs. now rewrite andb_true_iff, !Nat.eqb_eq. Qed.
Theorem fresh p l r e : p < l -> belongs p l r e = false.
Proof. unfold belongs. intro L. assert (Nat.eqb p l = false) as E by (apply Nat.eqb_neq; lia).
  now rewrite E. Qed.
Print Assumptions exact.
Print Assumptions fresh.
End CheckpointOccupancy.

(* A posted INSTALL can be unowned without being reusable. Retirement is
   the release of physical custody, not consumption of the return queue.
   Reaping removes the charge but must agree with the planner on masks. *)
Module ReturnedGrant.
From Stdlib Require Import Bool.
Definition released (exposed terminal selecting : bool) :=
  negb selecting && (negb exposed || terminal).
Definition masked (exposed terminal selecting reaped : bool) :=
  negb (released exposed terminal selecting) && negb reaped.
Theorem pending_keeps_range selecting : masked true false selecting false = true.
Proof. destruct selecting; reflexivity. Qed.
Theorem selecting_keeps_range e t : masked e t true false = true.
Proof. reflexivity. Qed.
Theorem eligible_independent_of_reap e t s : released e t s = true ->
  masked e t s false = masked e t s true.
Proof. unfold masked. intros ->. reflexivity. Qed.
Print Assumptions pending_keeps_range.
Print Assumptions selecting_keeps_range.
Print Assumptions eligible_independent_of_reap.
End ReturnedGrant.
