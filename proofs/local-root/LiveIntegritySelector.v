(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool List Arith.
Import ListNotations.

(* A choice denotes the exact encoded member-bound selector, not merely its
   generation. None is an unreadable or unverifiable observation. The Pool
   owner holds publication still while gathering fresh observations. *)
Definition exact (selected : nat) (observed : option nat) : bool :=
  match observed with
  | Some actual => Nat.eqb selected actual
  | None => false
  end.

Record Member := {
  selected : nat;
  normal_a : option nat;
  normal_b : option nat;
  witness : option nat
}.

Definition matches (m : Member) : bool :=
  exact m.(selected) m.(normal_a) && exact m.(selected) m.(normal_b) &&
  exact m.(selected) m.(witness).

(* This read-only verdict does not run cold election or update either the
   saved choice or media. Existing semantic checks are still required. *)
Definition inspect (roster : list Member) (semantic_ok : bool) :=
  (forallb matches roster && semantic_ok, roster).

Lemma exact_is_fresh_match choice read : exact choice read = true -> read = Some choice.
Proof.
  destruct read as [actual|]; simpl; try discriminate.
  intros H. apply Nat.eqb_eq in H. now subst actual.
Qed.

Theorem clean_requires_each_exact_choice roster semantic_ok :
  fst (inspect roster semantic_ok) = true ->
  semantic_ok = true /\ forall m, In m roster ->
    m.(normal_a) = Some m.(selected) /\ m.(normal_b) = Some m.(selected) /\
    m.(witness) = Some m.(selected).
Proof.
  simpl. intros H. apply andb_true_iff in H as [Each Sem]. split; [exact Sem|].
  intros m MemberIn. apply forallb_forall with (x := m) in Each; [|exact MemberIn].
  unfold matches in Each. repeat rewrite andb_true_iff in Each.
  destruct Each as [[A B] W]. repeat split; now apply exact_is_fresh_match.
Qed.

Theorem lost_member_cannot_report_clean before choice after semantic_ok :
  fst (inspect (before ++ {| selected := choice; normal_a := None;
    normal_b := None; witness := None |} :: after) semantic_ok) = false.
Proof.
  simpl. rewrite forallb_app. simpl. destruct (forallb matches before); reflexivity.
Qed.

Theorem inspection_does_not_change_choices roster semantic_ok :
  snd (inspect roster semantic_ok) = roster.
Proof. reflexivity. Qed.

Print Assumptions clean_requires_each_exact_choice.
Print Assumptions lost_member_cannot_report_clean.
Print Assumptions inspection_does_not_change_choices.

(* A completed ordinary check returns evidence for the selected filesystem,
   whether the verdict passed or failed. A refusal before inspection has
   no filesystem evidence, and no verdict implies coverage of siblings. *)
Definition reported_filesystems (inspected : option (nat * bool)) : list nat :=
  match inspected with
  | Some (dataset, _) => [dataset]
  | None => []
  end.

Theorem integrity_report_covers_only_the_checked_dataset dataset verdict other :
  In other (reported_filesystems (Some (dataset, verdict))) <-> other = dataset.
Proof. simpl. intuition congruence. Qed.

Theorem refused_inspection_reports_no_checked_dataset :
  reported_filesystems None = [].
Proof. reflexivity. Qed.

Print Assumptions integrity_report_covers_only_the_checked_dataset.
Print Assumptions refused_inspection_reports_no_checked_dataset.

(* An explicit offline selector is not a request for the live owner's
   filesystem. Only the exact filesystem resolved under the offline claim
   can contribute evidence. A missing, non-filesystem, or unauthenticated
   entry is represented by None. *)
Definition explicit_offline_inspection (claim : bool) (exact_filesystem : option nat)
    (verdict : bool) : option (nat * bool) :=
  if claim then option_map (fun dataset => (dataset, verdict)) exact_filesystem else None.

Theorem explicit_selection_never_uses_live_authority exact_filesystem verdict :
  reported_filesystems (explicit_offline_inspection false exact_filesystem verdict) = [].
Proof. reflexivity. Qed.

Theorem explicit_selection_reports_only_the_admitted_filesystem exact_filesystem verdict dataset :
  In dataset (reported_filesystems (explicit_offline_inspection true exact_filesystem verdict))
  <-> exact_filesystem = Some dataset.
Proof.
  destruct exact_filesystem as [selected|]; simpl; intuition congruence.
Qed.

Print Assumptions explicit_selection_never_uses_live_authority.
Print Assumptions explicit_selection_reports_only_the_admitted_filesystem.
