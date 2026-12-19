(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

(* The adapter and FUSE negotiation consume one gate. A named attachment
   has no saved root request. Clean carrier replacement does not edit it. *)
Definition writeback (saved : option bool) (read_only : bool) :=
  match saved with Some requested => requested && negb read_only | None => false end.

Inductive rollback_route := RefuseWriteback | OtherChecks.
Definition rollback saved read_only :=
  if writeback saved read_only then RefuseWriteback else OtherChecks.

Theorem writable_replacement_retains_request requested :
  writeback (Some requested) false = requested.
Proof. apply andb_true_r. Qed.

Theorem read_only_and_named_carriers_disable_writeback saved read_only :
  writeback saved true = false /\ writeback None read_only = false.
Proof. destruct saved as [[]|]; reflexivity || (split; reflexivity). Qed.

Theorem retained_writeback_keeps_rollback_refusal :
  rollback (Some true) false = RefuseWriteback.
Proof. reflexivity. Qed.

Print Assumptions writable_replacement_retains_request.
Print Assumptions read_only_and_named_carriers_disable_writeback.
Print Assumptions retained_writeback_keeps_rollback_refusal.
