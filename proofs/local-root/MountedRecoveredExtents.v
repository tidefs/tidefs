(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List Arith Lia.
Import ListNotations.

(* The owner admits no concurrent edits between projection and completion.
   These abstract maps describe the allocator, selected manifest, and their
   pending extent-map obligations. Maps with equal images can be inherited;
   a written-key list alone is not the set of discharged obligations. *)
Definition image := nat -> nat.
Definition covers (live selected : image) (dirty : list nat) : Prop :=
  forall id, ~ In id dirty -> live id = selected id.

Definition project (live selected : image) (dirty : list nat) : image :=
  fun id => if in_dec Nat.eq_dec id dirty then live id else selected id.

Lemma complete_projection live selected dirty :
  covers live selected dirty -> forall id, project live selected dirty id = live id.
Proof.
  unfold covers, project. intros H id.
  destruct (in_dec Nat.eq_dec id dirty); [reflexivity | symmetry; auto].
Qed.

Inductive outcome := Refused | Uncertain | Selected.
Definition finish (answer : outcome) (selected candidate : image) (dirty : list nat)
    : image * list nat :=
  match answer with
  | Refused | Uncertain => (selected, dirty)
  | Selected => (candidate, [])
  end.

Lemma exact_selected_discharges live selected dirty :
  covers live selected dirty ->
  let '(next, remaining) := finish Selected selected (project live selected dirty) dirty in
  covers live next remaining /\ remaining = [].
Proof.
  simpl. intros H. split; [|reflexivity].
  intros id _. symmetry. apply complete_projection; exact H.
Qed.

Lemma no_selected_ack_keeps_obligations answer live selected dirty :
  answer <> Selected ->
  finish answer selected (project live selected dirty) dirty = (selected, dirty).
Proof. destruct answer; cbn; intros H; try reflexivity. contradiction H. reflexivity. Qed.

Definition edit (previous : image) (id version : nat) : image :=
  fun k => if Nat.eq_dec k id then version else previous k.

Lemma fresh_group_has_only_its_obligation live selected dirty id version :
  covers live selected dirty ->
  let '(next, remaining) := finish Selected selected (project live selected dirty) dirty in
  covers (edit live id version) next (id :: remaining) /\ length (id :: remaining) = 1.
Proof.
  simpl. intros H. split; [|reflexivity].
  intros k Hmiss. unfold edit. destruct (Nat.eq_dec k id).
  - subst. exfalso. apply Hmiss. left. reflexivity.
  - symmetry. apply complete_projection; exact H.
Qed.

(* The recovered allocator is hydrated from the authenticated extent maps,
   not from unselected writes. Replay marks all of its actual edits. *)
Definition hydrate (selected : image) := (selected, @nil nat).
Theorem hydrate_has_no_pending_extents selected :
  let '(allocator, obligations) := hydrate selected in
  covers allocator selected obligations /\ obligations = [].
Proof. simpl; split; [intros id _ |]; reflexivity. Qed.

Fixpoint replay (writes : list (nat * nat)) (live : image) (dirty : list nat)
  : image * list nat :=
  match writes with
  | [] => (live, dirty)
  | (id,value)::next => replay next (edit live id value) (id::dirty)
  end.

Lemma replay_preserves_coverage writes : forall live selected dirty,
  covers live selected dirty ->
  let '(next, tracked) := replay writes live dirty in covers next selected tracked.
Proof.
  induction writes as [|[id value] tail IH]; cbn; intros live selected dirty H.
  - exact H.
  - apply IH. intros key Hmiss. unfold edit.
    destruct (Nat.eq_dec key id).
    + subst. exfalso. apply Hmiss. left. reflexivity.
    + apply H. intros Hin. apply Hmiss. right. exact Hin.
Qed.

Theorem recovered_replay_still_projects_exactly selected writes :
  let '(next, dirty) := replay writes selected [] in
  forall key, project next selected dirty key = next key.
Proof.
  generalize (replay_preserves_coverage writes selected selected [] (fun id _ => eq_refl)).
  destruct (replay writes selected []) as [next dirty]. apply complete_projection.
Qed.
