(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

(* The owner resolves effective access from the selected source's committed
   catalog. Offline preflight and the writer consult their respective views. *)
Definition admits_rollback (source_read_only : bool) := negb source_read_only.

Definition offline_rollback_admitted (inspected recovered : bool) :=
  admits_rollback inspected && admits_rollback recovered.

Theorem read_only_source_refuses_rollback : admits_rollback true = false.
Proof. reflexivity. Qed.

Theorem offline_rollback_requires_both_writable_views inspected recovered :
  offline_rollback_admitted inspected recovered = true ->
  inspected = false /\ recovered = false.
Proof. destruct inspected, recovered; simpl; intuition discriminate. Qed.
