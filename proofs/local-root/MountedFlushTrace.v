(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia List.
Require Import MixedMirrorTail CheckpointPhaseTrace.
Import ListNotations.

(* Pair each serial consumer fsync to one nested mounted callback on the
   owner worker. At each layer only disjoint immediate children are charged.
   The producer supplies the clock and the parser validates the pairing;
   elapsed time is neither a durability claim nor CPU time. *)
Theorem mounted_flush_partition cut syscall callback phases :
  ordered (start syscall) (finish syscall) [callback] = true ->
  ordered (start callback) (finish callback) phases = true ->
  let client := after cut (start syscall) (finish syscall) in
  let mounted := after cut (start callback) (finish callback) in
  let children := wall cut phases in
  children + (mounted - children) + (client - mounted) = client.
Proof.
  intros H P. cbn.
  pose proof (ordered_clipped_phases_fit cut _ _ _ H) as Bounds.
  pose proof (ordered_clipped_phases_fit cut _ _ _ P) as Parts.
  cbn in Bounds. lia.
Qed.

Theorem flush_scopes_on_wrong_side_of_reply_are_refused :
  ordered 1 11 [Span 5 12] = false.
Proof. reflexivity. Qed.

(* Tracing prints a tick rounded down by less than one microsecond. For the
   upper bound on the clipped duration, only rounding the entry can inflate
   the interval. A syscall is nested in the consumer's nanosecond window. *)
Theorem clipped_printed_call_rounding cut entry reply printed_entry printed_reply :
  printed_entry <= entry -> entry < printed_entry + 1000 ->
  printed_reply <= reply ->
  after cut printed_entry printed_reply <= after cut entry reply + 999.
Proof. unfold after. lia. Qed.

Print Assumptions mounted_flush_partition.
Print Assumptions flush_scopes_on_wrong_side_of_reply_are_refused.
Print Assumptions clipped_printed_call_rounding.
