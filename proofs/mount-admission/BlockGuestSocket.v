(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

(* Path preflight grants nothing. Local guest activation needs the actual
   socket reservation under the Pool claim; serving additionally needs the
   pinned backend. This does not model guest I/O or crash recovery. *)
Definition writer_open (claim target reserved : bool) :=
  claim && target && reserved.

Definition serve (claim target reserved backend : bool) :=
  writer_open claim target reserved && backend.

(* Discovery alone is not target admission. The retained labels must agree
   with the requested Pool before even the socket reservation can proceed. *)
Definition admits_guest_target discovery retained_uuid retained_name :=
  discovery && retained_uuid && retained_name.

Definition may_reserve_guest_socket claim discovery uuid name :=
  claim && admits_guest_target discovery uuid name.

Theorem renamed_held_pool_refuses_guest_before_reservation claim discovery uuid :
  may_reserve_guest_socket claim discovery uuid false = false.
Proof. destruct claim, discovery, uuid; reflexivity. Qed.

Theorem guest_service_requires_held_pool_identity claim discovery uuid name reserved backend :
  serve claim (admits_guest_target discovery uuid name) reserved backend = true ->
  uuid = true /\ name = true.
Proof.
  destruct claim, discovery, uuid, name, reserved, backend; simpl; intuition discriminate.
Qed.

Theorem collision_refuses_writer claim target :
  writer_open claim target false = false.
Proof. destruct claim, target; reflexivity. Qed.

Theorem guest_service_requires_reservation_and_backend claim target reserved backend :
  serve claim target reserved backend = true ->
  claim = true /\ target = true /\ reserved = true /\ backend = true.
Proof. destruct claim, target, reserved, backend; simpl; intuition discriminate. Qed.

Print Assumptions collision_refuses_writer.
Print Assumptions guest_service_requires_reservation_and_backend.
Print Assumptions renamed_held_pool_refuses_guest_before_reservation.
Print Assumptions guest_service_requires_held_pool_identity.

(* A clustered guest reserves its actual listener before activating its
   holder. Reserving the listener does not authorize accepting requests. *)
Definition clustered_guest_start (reserved granted fenced : bool) :=
  (reserved, reserved && granted, reserved && granted && fenced).

Theorem failed_guest_bind_spends_no_activation_or_grant granted fenced :
  clustered_guest_start false granted fenced = (false, false, false).
Proof. reflexivity. Qed.

Theorem reserved_guest_socket_does_not_authorize_serving fenced :
  clustered_guest_start true false fenced = (true, false, false).
Proof. reflexivity. Qed.

Theorem guest_return_still_requires_fencing :
  clustered_guest_start true true false = (true, true, false).
Proof. reflexivity. Qed.

Print Assumptions failed_guest_bind_spends_no_activation_or_grant.
Print Assumptions reserved_guest_socket_does_not_authorize_serving.
Print Assumptions guest_return_still_requires_fencing.
