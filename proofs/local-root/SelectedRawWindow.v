(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import ZArith Lia.
Open Scope Z_scope.

(* The shared wire predicate establishes both bounds. Every whole frame
   assigned within a valid append range stays out of both reserved regions. *)
Theorem selected_window_contains_only_record_space
    data_start limit start stop frame_start frame_stop :
  data_start <= start -> stop <= limit ->
  start <= frame_start -> frame_start < frame_stop -> frame_stop <= stop ->
  data_start <= frame_start /\ frame_stop <= limit.
Proof. lia. Qed.

Theorem overlapping_reserved_prefix_refuses data_start start finish :
  start < data_start -> data_start <= finish -> ~(data_start <= start).
Proof. lia. Qed.

Print Assumptions selected_window_contains_only_record_space.
Print Assumptions overlapping_reserved_prefix_refuses.
