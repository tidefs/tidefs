(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

Inductive inspection_route := LiveOwner | OfflineDevices.
Inductive inspection := RefuseUnsupportedLimit | VerifyFull.

Definition plan (_ : inspection_route) (records bytes : option nat) : inspection :=
  match records, bytes with
  | None, None => VerifyFull
  | _, _ => RefuseUnsupportedLimit
  end.

Theorem requested_limit_does_not_start_full route records bytes :
  plan route records bytes = VerifyFull -> records = None /\ bytes = None.
Proof. destruct records, bytes; simpl; try discriminate; auto. Qed.

Theorem unbounded_still_runs_full route : plan route None None = VerifyFull.
Proof. reflexivity. Qed.

Print Assumptions requested_limit_does_not_start_full.
Print Assumptions unbounded_still_runs_full.
