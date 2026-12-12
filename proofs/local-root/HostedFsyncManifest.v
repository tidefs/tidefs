(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

Inductive Custody := Local | Posted | Terminal.
Definition may_release (s : Custody) :=
  match s with Posted => false | _ => true end.
Definition may_consume (s : Custody) (receipt frame birth : bool) :=
  match s with Terminal => receipt && frame && birth | _ => false end.

Theorem no_release_before_terminal : may_release Posted = false.
Proof. reflexivity. Qed.

Theorem verified_completion_requires_live_birth s receipt frame birth :
  may_consume s receipt frame birth = true ->
  s = Terminal /\ receipt = true /\ frame = true /\ birth = true.
Proof. destruct s, receipt, frame, birth; simpl; tauto || discriminate. Qed.

Print Assumptions no_release_before_terminal.
Print Assumptions verified_completion_requires_live_birth.
