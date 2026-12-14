(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List.
Import ListNotations.

(* The provider may propose a body, not change the selected namespace.
   Bugs after live admission are outside the model: select models the
   separate successful Pool publication, not a local staging step. *)
Inductive event := Candidate : list nat -> event | Admit | Select.
Record state := snapshot {
  durable : list nat;
  verified : bool;
  staged : bool
}.

Definition step (expected : list nat) (s : state) (e : event) : state :=
  match e with
  | Candidate decoded => snapshot (durable s)
      (if list_eq_dec Nat.eq_dec decoded expected then true else false) (staged s)
  | Admit => snapshot (durable s) (verified s) (staged s || verified s)
  | Select => snapshot (if staged s then expected else durable s) (verified s) (staged s)
  end.

Definition run expected old events := fold_left (step expected) events (snapshot old false false).

Theorem no_selection_keeps_predecessor expected events s :
  ~ In Select events ->
  durable (fold_left (step expected) events s) = durable s.
Proof.
  revert s; induction events as [|e rest IH]; intros s H; simpl; auto.
  rewrite IH by (intro H'; apply H; right; exact H').
  destruct e; simpl; auto. exfalso; apply H; left; reflexivity.
Qed.

Theorem damaged_candidate_cannot_change_selection expected old decoded :
  decoded <> expected -> durable (run expected old [Candidate decoded; Admit; Select]) = old.
Proof.
  intro H. simpl. destruct (list_eq_dec Nat.eq_dec decoded expected); congruence.
Qed.

Theorem exact_candidate_needs_admission_and_selection expected old :
  durable (run expected old [Candidate expected; Select]) = old /\
  durable (run expected old [Candidate expected; Admit]) = old /\
  durable (run expected old [Candidate expected; Admit; Select]) = expected.
Proof.
  simpl. destruct (list_eq_dec Nat.eq_dec expected expected); tauto.
Qed.

Print Assumptions no_selection_keeps_predecessor.
Print Assumptions damaged_candidate_cannot_change_selection.
Print Assumptions exact_candidate_needs_admission_and_selection.
