(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

Inductive receiver_terminal := ReceiverFailed | ReceiverDurable | ReceiverHandedOff.
Definition may_export receiver retired :=
  match receiver with
  | ReceiverFailed => false
  | ReceiverDurable => true
  | ReceiverHandedOff => retired
  end.

Definition discharge dataset group selected_dataset selected_group final_barrier :=
  (dataset =? selected_dataset) && (group <=? selected_group) && final_barrier.

Theorem no_export_on_handoff_alone : may_export ReceiverHandedOff false = false.
Proof. reflexivity. Qed.

Theorem no_export_after_failed_receiver retired : may_export ReceiverFailed retired = false.
Proof. reflexivity. Qed.

Theorem group_commit_is_not_the_final_barrier d g selected through :
  discharge d g selected through false = false.
Proof. unfold discharge. now rewrite andb_false_r. Qed.

Theorem the_barrier_covers_only_its_attachment d g selected through :
  discharge d g selected through true = true -> d = selected.
Proof. unfold discharge. rewrite andb_true_r, andb_true_iff, Nat.eqb_eq. intuition. Qed.
