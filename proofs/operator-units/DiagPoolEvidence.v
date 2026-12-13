(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List.
Import ListNotations.

Inductive label_state := Exported | Other.

Definition exported (state : label_state) : bool :=
  match state with Exported => true | Other => false end.

(* The observations are read-only and do not hold Pool ownership. A scanner
   provides a root only after its result still identifies the exported Pool. *)
Definition reported_txg (states : list label_state) (root : option nat) : option nat :=
  match states with
  | [] => None
  | _ => if forallb exported states then root else None
  end.

Theorem reported_root_requires_exported_labels states root txg :
  reported_txg states root = Some txg ->
  states <> [] /\ Forall (fun state => state = Exported) states /\ root = Some txg.
Proof.
  destruct states as [|s states]; [discriminate|].
  unfold reported_txg.
  destruct (forallb exported (s :: states)) eqn:H; [|discriminate].
  intro Root. split; [discriminate|]. split; [|exact Root].
  apply Forall_forall. intros state Member.
  apply forallb_forall with (x := state) in H; [|exact Member].
  destruct state; [reflexivity|discriminate].
Qed.

Theorem absent_root_is_not_reported states : reported_txg states None = None.
Proof.
  destruct states as [|s states]; [reflexivity|].
  unfold reported_txg. destruct (forallb exported (s :: states)); reflexivity.
Qed.

Print Assumptions reported_root_requires_exported_labels.
Print Assumptions absent_root_is_not_reported.
