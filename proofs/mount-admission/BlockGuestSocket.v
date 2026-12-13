(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

(* Path preflight grants nothing. Local guest activation needs the actual
   socket reservation under the Pool claim; serving additionally needs the
   pinned backend. This does not model guest I/O or crash recovery. *)
Definition writer_open (claim target reserved : bool) :=
  claim && target && reserved.

Definition serve (claim target reserved backend : bool) :=
  writer_open claim target reserved && backend.

Theorem collision_refuses_writer claim target :
  writer_open claim target false = false.
Proof. destruct claim, target; reflexivity. Qed.

Theorem guest_service_requires_reservation_and_backend claim target reserved backend :
  serve claim target reserved backend = true ->
  claim = true /\ target = true /\ reserved = true /\ backend = true.
Proof. destruct claim, target, reserved, backend; simpl; intuition discriminate. Qed.

Print Assumptions collision_refuses_writer.
Print Assumptions guest_service_requires_reservation_and_backend.
