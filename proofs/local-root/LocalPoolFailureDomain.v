(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

(* The local Pool adapter supplies device identity to its planner. It does
   not have independent node or rack membership to authorize new placement.
   This model checks only that admission boundary, not the physical topology. *)
Inductive level := Device | Node | Rack | Datacenter.
Inductive mode := Create | Writable | MissingMemberRebuild | Inspect | MountAccessProbe.

Definition can_change_media m :=
  match m with Create | Writable | MissingMemberRebuild => true | _ => false end.

Definition admitted m requested :=
  match requested with
  | Device => true
  | Node | Rack | Datacenter => negb (can_change_media m)
  end.

(* Opening an admitted write-capable handle is permission, not a write. *)
Definition may_open_for_mutation m requested :=
  admitted m requested && can_change_media m.

Theorem only_device_identity_authorizes_local_placement m requested :
  may_open_for_mutation m requested = true -> requested = Device.
Proof.
  destruct m, requested;
    cbv [may_open_for_mutation admitted can_change_media negb andb]; congruence.
Qed.

Theorem unsupported_mutating_open_refuses m requested :
  can_change_media m = true -> requested <> Device -> admitted m requested = false.
Proof. destruct m, requested; simpl; intuition congruence. Qed.

Theorem read_only_open_is_not_a_placement_claim m requested :
  can_change_media m = false ->
  admitted m requested = true /\ may_open_for_mutation m requested = false.
Proof.
  destruct m, requested;
    cbv [may_open_for_mutation admitted can_change_media negb andb]; intuition congruence.
Qed.

Theorem device_admission_is_unchanged m : admitted m Device = true.
Proof. reflexivity. Qed.
