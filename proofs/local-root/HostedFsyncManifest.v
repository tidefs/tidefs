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

(* The provider ticket caps pinned read frames, not dirty images. The
   existing write credit may already be occupied by an independent close. *)
Definition manifest_work (s : Custody) :=
  match s with Posted | Terminal => true | Local => false end.
Definition may_admit_write (write_credit_in_use : bool) :=
  negb write_credit_in_use.
Definition may_materialize (s : Custody) (write_credit attested : bool) :=
  match s with Terminal => write_credit && attested | _ => false end.

Theorem posted_read_allows_independent_close :
  manifest_work Posted = true /\ may_admit_write false = true.
Proof. reflexivity || (split; reflexivity). Qed.

Theorem resumption_requires_terminal_write_credit_and_exact_mount s write_credit attested :
  may_materialize s write_credit attested = true ->
  s = Terminal /\ write_credit = true /\ attested = true.
Proof. destruct s, write_credit, attested; simpl; tauto || discriminate. Qed.

Print Assumptions posted_read_allows_independent_close.
Print Assumptions resumption_requires_terminal_write_credit_and_exact_mount.
