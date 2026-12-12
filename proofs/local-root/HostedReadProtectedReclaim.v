(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

Inductive handoff := ProtectedFiles | VolumeRelease | Checkpoint.

Definition joins operation qualified :=
  match operation with ProtectedFiles => qualified | _ => false end.

Definition keep_binding healthy same_mount same_inode clean source binding :=
  healthy && same_mount && same_inode && clean && source && binding.

Definition may_reply joining terminal verified current :=
  negb joining && terminal && verified && current.

Theorem other_handoffs_withdraw qualified :
  joins VolumeRelease qualified = false /\ joins Checkpoint qualified = false.
Proof. split; reflexivity. Qed.

Theorem verified_bytes_wait_for_reclaim :
  may_reply true true true true = false.
Proof. reflexivity. Qed.

Theorem exact_binding_survives_healthy_protected_turn :
  may_reply false true true (keep_binding true true true true true true) = true.
Proof. reflexivity. Qed.

Theorem lost_binding_or_file_cannot_be_restored healthy same_mount same_inode clean source binding :
  same_inode = false \/ binding = false ->
  keep_binding healthy same_mount same_inode clean source binding = false.
Proof.
  intros [H | H]; rewrite H; unfold keep_binding; now repeat rewrite andb_false_r.
Qed.

Theorem uncertainty_cannot_authorize_reply same_mount same_inode clean source binding :
  may_reply false true true (keep_binding false same_mount same_inode clean source binding) = false.
Proof. reflexivity. Qed.

Print Assumptions other_handoffs_withdraw.
Print Assumptions verified_bytes_wait_for_reclaim.
Print Assumptions exact_binding_survives_healthy_protected_turn.
Print Assumptions lost_binding_or_file_cannot_be_restored.
Print Assumptions uncertainty_cannot_authorize_reply.
