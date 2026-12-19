(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Arith Lia.
Import ListNotations.

(* One online turn about the same immutable subjects. An observation only
   enters a list after a successful barrier and exact receipt/frame replay.
   Writable reopen and the on-disk implementation of replay are external. *)
Definition all_members (roster seen : list nat) := incl roster seen.
Record batch := B {
  prepared : list nat; committed : list nat;
  retired : list nat; cleared : list nat
}.
Section Online.
Variable roster : list nat.
Inductive step : batch -> batch -> Prop :=
| Prepare p c r f i : In i roster ->
    step (B p c r f) (B (i :: p) c r f)
| Commit p c r f i : In i roster -> all_members roster p ->
    step (B p c r f) (B p (i :: c) r f)
| Retire p c r f i : In i roster -> all_members roster c ->
    step (B p c r f) (B p c (i :: r) f)
| Clear p c r f i : In i roster -> all_members roster r ->
    step (B p c r f) (B p c r (i :: f)).
Inductive reachable : batch -> Prop :=
| Start : reachable (B [] [] [] [])
| Advance a b : reachable a -> step a b -> reachable b.

Theorem committed_implies_prepared b : reachable b ->
  committed b <> [] -> all_members roster (prepared b).
Proof.
  intros H; induction H as [|a b Ha IH Hs]; [simpl; tauto|].
  destruct Hs; simpl in *.
  - intros Hc member Hmember. right. apply (IH Hc); exact Hmember.
  - intros _. assumption.
  - exact IH.
  - exact IH.
Qed.

Theorem retired_implies_committed b : reachable b ->
  retired b <> [] -> all_members roster (committed b).
Proof.
  intros H; induction H as [|a b Ha IH Hs]; [simpl; tauto|].
  destruct Hs; simpl in *.
  - exact IH.
  - intros Hr member Hmember. right. apply (IH Hr); exact Hmember.
  - intros _. assumption.
  - exact IH.
Qed.

Theorem cleared_implies_retired b : reachable b ->
  cleared b <> [] -> all_members roster (retired b).
Proof.
  intros H; induction H as [|a b Ha IH Hs]; [simpl; tauto|].
  destruct Hs; simpl in *.
  - exact IH.
  - exact IH.
  - intros Hf member Hmember. right. apply (IH Hf); exact Hmember.
  - intros _. assumption.
Qed.

Definition may_reply b := all_members roster (cleared b).
Theorem reply_accounts_for_every_target b : reachable b -> roster <> [] ->
  may_reply b -> all_members roster (retired b) /\ all_members roster (committed b)
    /\ all_members roster (prepared b).
Proof.
  intros H Hroster Hclear.
  destruct roster as [|i rest] eqn:E; [contradiction|].
  assert (witness : In i roster) by (rewrite E; simpl; auto).
  assert (cleared b <> []) by (intro Hnil; specialize (Hclear i witness); now rewrite Hnil in Hclear).
  pose proof (cleared_implies_retired _ H H0) as R.
  assert (retired b <> []) by (intro Hnil; specialize (R i witness); now rewrite Hnil in R).
  pose proof (retired_implies_committed _ H H1) as C.
  assert (committed b <> []) by (intro Hnil; specialize (C i witness); now rewrite Hnil in C).
  split; [now rewrite <- E|split; [now rewrite <- E|rewrite <- E; eauto using committed_implies_prepared]].
Qed.
End Online.

(* Put frames and three retirement frames consume physical credit. On the
   exact three-member roster with two data shards the logical allowance is
   twice the most constrained member's physical credit. The frame bounds,
   reservations and placement in one span are furnished by Pool/Store. *)
Definition spend prep commit stop := prep + commit + 3 * stop.
Theorem prefix_preserves_existing_custody credit claim prep commit stop used :
  used <= spend prep commit stop ->
  2 * spend prep commit stop + claim <= 2 * credit ->
  claim <= 2 * (credit - used).
Proof. unfold spend; lia. Qed.

Theorem member_charge_rounds_up claim :
  claim <= 2 * (claim / 2 + claim mod 2) /\
  (forall n, claim <= 2 * n -> claim / 2 + claim mod 2 <= n).
Proof.
  pose proof (Nat.div_mod claim 2 ltac:(discriminate)) as D.
  pose proof (Nat.mod_upper_bound claim 2 ltac:(discriminate)) as M.
  split; [lia|intros; lia].
Qed.

Print Assumptions committed_implies_prepared.
Print Assumptions retired_implies_committed.
Print Assumptions cleared_implies_retired.
Print Assumptions reply_accounts_for_every_target.
Print Assumptions prefix_preserves_existing_custody.
Print Assumptions member_charge_rounds_up.

(* The next cursor selection is about the same live graph. Its predecessor
   may still be read during a split selection but cannot need a retired
   candidate. A cursor can advance only across either a protected key or a
   completed handoff, and held keys must not enter that handoff. *)
Definition cursor_step (selected held complete : list nat) key :=
  In key selected \/ (In key complete /\ ~ In key held).
Theorem cursor_never_crosses_unreleased selected held complete prefix :
  Forall (cursor_step selected held complete) prefix ->
  forall key, In key prefix -> ~ In key selected ->
  In key complete /\ ~ In key held.
Proof.
  intros H key P S. apply Forall_forall with (x := key) in H; auto.
  unfold cursor_step in H. tauto.
Qed.
Theorem retiring_leaves_both_selectable_graphs_untouched (prior next held : list nat) key :
  prior = next -> (~ In key prior /\ ~ In key held) ->
  ~ In key (prior ++ next ++ held).
Proof. intros <- [H Hheld]. repeat rewrite in_app_iff. tauto. Qed.
Print Assumptions cursor_never_crosses_unreleased.
Print Assumptions retiring_leaves_both_selectable_graphs_untouched.

(* The release-plan publication preserves the same Data floor even before
   a cursor exists. Plan bytes alone cannot imply either funding or release.
   Pool supplies exact member charges and a durable dependency barrier. *)
Definition funded_plan credit claim stage select :=
  stage + select + (claim / 2 + claim mod 2) <= credit.

Theorem plan_prefix_preserves_custody credit claim stage select used :
  funded_plan credit claim stage select -> used <= stage + select ->
  claim <= 2 * (credit - used).
Proof.
  unfold funded_plan.
  pose proof (proj1 (member_charge_rounds_up claim)). lia.
Qed.

Inductive plan_phase := Original | Staged | Sealed | Selected.
Inductive plan_publication (funded : Prop) : plan_phase -> Prop :=
| plan_original : plan_publication funded Original
| plan_stage : funded -> plan_publication funded Original -> plan_publication funded Staged
| plan_seal : plan_publication funded Staged -> plan_publication funded Sealed
| plan_select : plan_publication funded Sealed -> plan_publication funded Selected.

Theorem rejected_plan_cannot_stage funded phase :
  ~ funded -> plan_publication funded phase -> phase = Original.
Proof. intros No H; induction H; intuition congruence. Qed.

Theorem selected_plan_has_sealed_dependencies funded :
  plan_publication funded Selected -> plan_publication funded Sealed.
Proof. now inversion 1. Qed.

Print Assumptions plan_prefix_preserves_custody.
Print Assumptions rejected_plan_cannot_stage.
Print Assumptions selected_plan_has_sealed_dependencies.
