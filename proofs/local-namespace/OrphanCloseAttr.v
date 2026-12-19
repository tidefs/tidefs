(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

(* The adapter hands off metadata, not an open handle or a storage pin. *)
Record file_attr := attrs { inode : nat; size : nat; mode : nat; mtime : nat; links : nat }.

Definition final_close (local_linux last_close released : bool) (refs : nat)
    (saved : option file_attr) (final : file_attr) : option file_attr :=
  match saved with
  | None => None
  | Some _ =>
      if local_linux && last_close && released && negb (refs =? 0) && (links final =? 0)
      then Some final else saved
  end.

Definition forget (remaining : nat) (saved : option file_attr) : option file_attr :=
  if remaining =? 0 then None else saved.

Theorem successful_final_close_uses_latest_attributes refs saved final :
  links final = 0 ->
  final_close true true true (S refs) (Some saved) final = Some final.
Proof. unfold final_close. cbn. now intros ->. Qed.

Theorem nonfinal_failed_or_guest_close_keeps_projection local_linux last_close released refs saved final :
  local_linux = false \/ last_close = false \/ released = false ->
  final_close local_linux last_close released refs saved final = saved.
Proof. unfold final_close. destruct saved, local_linux, last_close, released; simpl; intuition discriminate. Qed.

Theorem final_forget_retires_attributes refs saved final :
  forget 0 (final_close true true true refs saved final) = None.
Proof. reflexivity. Qed.

Theorem final_close_does_not_create_projection local_linux last_close released refs final :
  final_close local_linux last_close released refs None final = None.
Proof. reflexivity. Qed.

Print Assumptions successful_final_close_uses_latest_attributes.
Print Assumptions nonfinal_failed_or_guest_close_keeps_projection.
Print Assumptions final_forget_retires_attributes.
Print Assumptions final_close_does_not_create_projection.
