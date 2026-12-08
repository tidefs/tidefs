(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

(* The delegated attachment may be reserved (not yet started), serving,
   or draining: it owns its reservation until cleanup returns custody.
   Attachment admission and the export attempt share the same lock. *)
Inductive BlockCustody := Returned | Held.
Record Owner := { block : BlockCustody; closing : bool }.
Inductive Attempt := Refused | UnmountFailed | Draining.

Definition attach s :=
  if closing s then s else {| block := Held; closing := false |}.

Definition export s (unmount_succeeds : bool) : Attempt * Owner :=
  match block s with
  | Held => (Refused, s)
  | Returned =>
      if unmount_succeeds then (Draining, {| block := Returned; closing := true |})
      else (UnmountFailed, s)
  end.

Theorem block_custody_refuses_before_unmount s ok :
  block s = Held -> export s ok = (Refused, s).
Proof. unfold export. now intros ->. Qed.

Theorem a_concurrent_attach_either_blocks_export_or_is_excluded s ok :
  closing s = false ->
  export (attach s) ok = (Refused, attach s) /\
  (forall next, export s ok = (Draining, next) ->
     block next = Returned /\ attach next = next).
Proof.
  intros Open. split.
  - apply block_custody_refuses_before_unmount. unfold attach. now rewrite Open.
  - unfold export. destruct (block s), ok; intros next H; inversion H.
    split; reflexivity.
Qed.

Theorem failed_unmount_does_not_close_admission s :
  block s = Returned -> export s false = (UnmountFailed, s).
Proof. unfold export. now intros ->. Qed.

Print Assumptions block_custody_refuses_before_unmount.
Print Assumptions a_concurrent_attach_either_blocks_export_or_is_excluded.
Print Assumptions failed_unmount_does_not_close_admission.
