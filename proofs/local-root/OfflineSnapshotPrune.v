(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool List.
Import ListNotations.

(* The retention planner supplies the selected regular snapshots and their
   authenticated hold flags. A writable recovery must plan again before
   deleting; an empty selection can return the read-only report immediately. *)
Definition deletions (held : list bool) := filter negb held.

Inductive Admission := Refused | ReadOnlyReport | OpenWriter.
Definition admission (authenticated_claim : bool) (selected : list bool) :=
  if authenticated_claim then
    match deletions selected with
    | [] => ReadOnlyReport
    | _ => OpenWriter
    end
  else Refused.

Theorem no_claim_no_writer selected : admission false selected = Refused.
Proof. reflexivity. Qed.

Theorem all_held_returns_read_only selected :
  Forall (fun b => b = true) selected -> admission true selected = ReadOnlyReport.
Proof.
  intro H; assert (deletions selected = []) as Empty.
  { induction H as [| b rest Held H IH]; cbn [deletions filter]; auto.
    now rewrite Held. }
  unfold admission. now rewrite Empty.
Qed.

Theorem writer_requires_an_unheld_selection selected :
  admission true selected = OpenWriter -> In false selected.
Proof.
  unfold admission, deletions. destruct (filter negb selected) as [| b rest] eqn:Selected;
    [discriminate|]. intros _. assert (In b (filter negb selected)) as Present.
  { rewrite Selected. now left. }
  apply filter_In in Present as [Present Unheld].
  destruct b; [discriminate|assumption].
Qed.
