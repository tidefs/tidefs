(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

Inductive publication := preparing | selecting | selected | fenced.
Inductive job := body | append | ordinary_mutation.
Definition admits p j :=
  match p, j with
  | selecting, body | preparing, _ | selected, _ => true
  | _, _ => false
  end.
Definition may_reply p durable_tail :=
  match p with selected => durable_tail | _ => false end.
Definition retire_transaction p :=
  match p with selected => true | _ => false end.

Theorem only_disjoint_body_phase_is_admitted j :
  admits selecting j = true -> j = body.
Proof. now destruct j. Qed.

Theorem reply_requires_selected_root_and_finished_tail p tail :
  may_reply p tail = true -> p = selected /\ tail = true.
Proof. now destruct p. Qed.

Theorem pending_selector_does_not_retire_transaction :
  retire_transaction selecting = false.
Proof. reflexivity. Qed.

Print Assumptions only_disjoint_body_phase_is_admitted.
Print Assumptions reply_requires_selected_root_and_finished_tail.
