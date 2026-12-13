(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

(* The CLI can delegate a key seal to the selected live Pool owner. A
   path that only identifies exported members does not confer authority
   to write a host keystore. The owner's commit protocol is separate. *)
Inductive destination := SelectedPool | HostDirectory.

Definition seal_ack (owner_reachable committed : bool) (target : destination) :=
  match target with
  | SelectedPool => owner_reachable && committed
  | HostDirectory => false
  end.

Theorem seal_ack_requires_selected_owner_and_commit owner committed target :
  seal_ack owner committed target = true ->
  target = SelectedPool /\ owner = true /\ committed = true.
Proof. destruct target, owner, committed; simpl; intuition discriminate. Qed.

Theorem offline_seal_cannot_ack committed target :
  seal_ack false committed target = false.
Proof. destruct target; reflexivity. Qed.

Print Assumptions seal_ack_requires_selected_owner_and_commit.
Print Assumptions offline_seal_cannot_ack.
