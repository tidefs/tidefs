(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia.

(* The filesystem supplies exact exclusion; physical selection, not the
   release or queue entry, permits spending the already-proved new range. *)
Definition may_reuse retained pair_verified settled held covered old_birth new_birth :=
  negb retained && pair_verified && settled && negb held && covered && (old_birth <? new_birth).

Theorem rejects_unsettled_or_retained held pair_verified covered old_birth new_birth :
  may_reuse true pair_verified true held covered old_birth new_birth = false /\
  may_reuse false pair_verified false held covered old_birth new_birth = false.
Proof. unfold may_reuse. destruct pair_verified; split; reflexivity. Qed.

Theorem reuse_requires_new_birth retained verified settled held covered old_birth new_birth :
  may_reuse retained verified settled held covered old_birth new_birth = true -> old_birth < new_birth.
Proof. unfold may_reuse. rewrite andb_true_iff. intros [_ H]. now apply Nat.ltb_lt. Qed.

(* The ordinary planner vouched for [start,end) in the projected inventory.
   Reserve only an aligned suffix supplied by the caller. A smaller funded
   runway must cost neither its append floor nor an unreserved birth. *)
Theorem split_funded_suffix start finish minimum suffix grant rows births :
  minimum + suffix <= finish - start -> 0 < grant -> grant <= suffix -> rows <= births ->
  start <= finish - suffix /\ minimum <= finish - suffix - start /\
  finish - suffix < finish /\ rows <= births.
Proof. intros. repeat split; lia. Qed.

(* The preference is only a split of a range already proved free in the
   successor. It neither expands the window nor chooses outside its suffix. *)
Theorem preferred_address_preserves_append start finish floor old old_end cap :
  start + floor <= old -> old < old_end -> old_end <= finish -> finish - old <= cap ->
  start <= old /\ floor <= old - start /\ old_end <= finish /\ finish - old <= cap.
Proof. intros. repeat split; lia. Qed.

Print Assumptions rejects_unsettled_or_retained.
Print Assumptions reuse_requires_new_birth.
Print Assumptions split_funded_suffix.
Print Assumptions preferred_address_preserves_append.
