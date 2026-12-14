(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

Definition append_requested (saved : bool) (current : option bool) :=
  match current with Some flag => flag | None => saved end.

(* Current is only supplied for ordinary Linux WRITE. Kernel page writeback
   selects the absolute offset independently of either flag. *)
Definition write_offset (cached saved : bool) current (requested eof : nat) :=
  if cached then requested
  else if append_requested saved current then eof else requested.

Lemma clearing_current_append_preserves_offset requested eof :
  write_offset false true (Some false) requested eof = requested.
Proof. reflexivity. Qed.

Lemma current_append_selects_eof saved requested eof :
  write_offset false saved (Some true) requested eof = eof.
Proof. reflexivity. Qed.

Lemma page_writeback_preserves_offset saved current requested eof :
  write_offset true saved current requested eof = requested.
Proof. reflexivity. Qed.

Print Assumptions clearing_current_append_preserves_offset.
Print Assumptions current_append_selects_eof.
Print Assumptions page_writeback_preserves_offset.
