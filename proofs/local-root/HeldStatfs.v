(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.Bool.

Inductive error := Stale | Io.
Inductive reply := Counters (total free : nat) | Failed (why : error).

(* The adapter already owns one selected engine. Transport determines
   whether the supplied node ID participates in admission, not routing. *)
Definition statfs (local_linux guest : bool) (node_error : option error)
    (mounted_engine : reply) : reply :=
  if local_linux && negb guest then mounted_engine
  else match node_error with Some err => Failed err | None => mounted_engine end.

Theorem local_reports_selected_mount node_error mounted_engine :
  statfs true false node_error mounted_engine = mounted_engine.
Proof. reflexivity. Qed.

Theorem local_does_not_override_capacity_error node_error err :
  statfs true false node_error (Failed err) = Failed err.
Proof. reflexivity. Qed.

Theorem guest_keeps_node_admission local_linux err mounted_engine :
  statfs local_linux true (Some err) mounted_engine = Failed err.
Proof. now destruct local_linux. Qed.

Theorem other_transports_keep_node_admission guest err mounted_engine :
  statfs false guest (Some err) mounted_engine = Failed err.
Proof. reflexivity. Qed.

Print Assumptions local_reports_selected_mount.
Print Assumptions local_does_not_override_capacity_error.
Print Assumptions guest_keeps_node_admission.
Print Assumptions other_transports_keep_node_admission.
