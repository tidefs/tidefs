(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool.
Import ListNotations.
Require Import ReceiptedCheckpoint.

(* The sole admitted member has one current receipt. Its payload is
   independently verified against that receipt before pruning can begin.
   Both selector outcomes use that same receipt. An exact obligation can be
   released with its row only when the superior authority is selected. *)
Section Retention.
Context {Payload : Type}.
Variable matches : Payload -> Payload -> bool.
Hypothesis exact : forall named stored, matches named stored = true <-> stored = named.

Definition retained {Record : Type} (converged : bool)
    (hold : Record -> bool) (history : list Record) : list Record :=
  if converged then filter hold history else history.

Theorem interrupted_replacement_retains_all_history {Record : Type} hold (history : list Record) :
  retained false hold history = history.
Proof. reflexivity. Qed.

Theorem exact_hold_never_omitted {Record : Type} converged hold (history : list Record) record :
  hold record = true -> In record history -> In record (retained converged hold history).
Proof. intros H I. destruct converged; simpl; auto. apply filter_In; auto. Qed.

Theorem verified_current_pair_does_not_depend_on_history named latest hold prior committed :
  matches named latest = true ->
  read_checkpoint matches named (Readable latest) (retained committed hold prior) = Some named.
Proof. intro M. simpl. rewrite M. now apply exact in M as ->. Qed.

Definition obligation_retained selected held authorized := negb (selected && negb held && authorized).

Theorem no_freed_lifetime_with_a_visible_obligation selected held authorized :
  obligation_retained selected held authorized = false ->
  selected = true /\ held = false /\ authorized = true.
Proof. now destruct selected, held, authorized. Qed.
End Retention.
