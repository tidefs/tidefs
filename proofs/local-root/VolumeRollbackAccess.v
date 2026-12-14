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

(* An empty captured map has no node to read. A referenced top-level node
   must authenticate before either opening the offline writer or selecting
   a replacement. Deeper nodes and payloads are outside this check. *)
Definition admits_map_root (readable : option bool) :=
  match readable with None => true | Some verified => verified end.

Theorem unreadable_map_root_refuses_rollback : admits_map_root (Some false) = false.
Proof. reflexivity. Qed.

Theorem empty_map_root_needs_no_read : admits_map_root None = true.
Proof. reflexivity. Qed.
