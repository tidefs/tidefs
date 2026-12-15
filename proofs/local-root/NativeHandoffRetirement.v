(* SPDX-License-Identifier: GPL-2.0-Only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* Inventory projection is built while the native owner still has exclusive
   custody. Closed view and exact graph/receipt classification come from the
   existing suffix verifier; neither the later FUSE write nor a kind tag is
   evidence for excluding a birth. *)
Definition omit (oldest : nat) (protected : list nat) (b : nat) : bool :=
  (oldest <? b) && negb (existsb (Nat.eqb b) protected).

Lemma omit_preserves : forall oldest protected b,
  b <= oldest \/ In b protected -> omit oldest protected b = false.
Proof.
  intros oldest protected b [H|H]; unfold omit.
  - apply Nat.ltb_ge in H. now rewrite H.
  - assert (existsb (Nat.eqb b) protected = true).
    { apply existsb_exists. exists b. now rewrite Nat.eqb_refl. }
    now rewrite H0, andb_false_r.
Qed.

Record Handoff := { live : list nat; previous : list nat; siblings : list nat }.
Definition roots (h : Handoff) := live h ++ previous h ++ siblings h.
Definition keep (floor : nat) (h : Handoff) (inventory : list nat) :=
  filter (fun b => negb (omit floor (live h ++ previous h) b)) inventory.

Theorem same_recovery_before_and_after : forall floor h inventory b,
  Forall (fun n => n <= floor) (siblings h) ->
  In b (roots h) -> In b inventory -> In b (keep floor h inventory).
Proof.
  intros floor h inventory b Closed Selected Present.
  apply filter_In; split; [assumption|].
  rewrite omit_preserves; [reflexivity|].
  unfold roots in Selected. rewrite app_assoc in Selected.
  apply in_app_or in Selected. destruct Selected as [Both|S].
  - right; exact Both.
  - left; rewrite Forall_forall in Closed; exact (Closed b S).
Qed.

Inductive Choice := Unstaged | Staged | Split | Verified.
Definition can_lend (p : Choice) (exact_check : bool) :=
  match p with Verified => exact_check | _ => false end.

Theorem no_lend_on_split_or_uncertain : forall phase exact,
  can_lend phase exact = true -> phase = Verified /\ exact = true.
Proof. destruct phase; simpl; intuition discriminate. Qed.

(* Clean refusal does not install a retaining inventory in place of a
   failed optional projection; there is no new credit or selected state.
   A staged failure fences, rather than retrying the next operation. *)
Inductive Outcome := Skipped | Completed | Fenced.
Definition finish (project_ready started confirmed : bool) : Outcome :=
  if project_ready && confirmed then Completed else
  if started then Fenced else Skipped.

Theorem clean_refusal_skips : forall confirmed,
  finish false false confirmed = Skipped.
Proof. reflexivity. Qed.

Theorem media_uncertainty_fences : forall ready,
  finish ready true false = Fenced.
Proof. now destruct ready. Qed.
