(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

Inductive turn := Idle | ProtectedReclaim | Uncertain.
Definition may_admit t source :=
  match t with Idle => source | _ => false end.
Definition may_reuse outstanding := negb outstanding.
Definition may_reply t outstanding verified original live :=
  match t with
  | Idle => negb outstanding && verified && (original =? live)
  | _ => false
  end.

Theorem no_admission_reply_or_reuse_during_protected_turn
    source verified original live :
  may_admit ProtectedReclaim source = false /\
  may_reply ProtectedReclaim true verified original live = false /\
  may_reuse true = false.
Proof. repeat split. Qed.

Theorem unchanged_verified_reply_after_successful_turn view :
  may_reply Idle false true view view = true.
Proof. unfold may_reply. now rewrite Nat.eqb_refl. Qed.

Theorem failed_turn_or_changed_view_refuses_exact_bytes original live :
  may_reply Uncertain false true original live = false /\
  (original <> live -> may_reply Idle false true original live = false).
Proof. split; [reflexivity|intros H]. unfold may_reply.
  now rewrite (proj2 (Nat.eqb_neq _ _) H).
Qed.

Print Assumptions no_admission_reply_or_reuse_during_protected_turn.
Print Assumptions unchanged_verified_reply_after_successful_turn.
Print Assumptions failed_turn_or_changed_view_refuses_exact_bytes.
