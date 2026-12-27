(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia.

(* The Store checks this phase on the original detached reservation. A
   weak certificate names a grant but does not keep its provider alive. *)
Inductive Phase := WriteOnly | BoundToAppend | AppendJoined | BodySelecting.
Definition certify phase same live sole :=
  match phase with WriteOnly => same && live && sole | _ => false end.
Definition bind phase same live sole ranges names births :=
  if certify phase same live sole && ranges && names && births
  then Some BoundToAppend else None.
Definition join phase same live exact :=
  match phase with
  | BoundToAppend => if same && live && exact then Some AppendJoined else None
  | _ => None
  end.
Definition select phase :=
  match phase with WriteOnly | AppendJoined => true | _ => false end.

Theorem no_bind_without_the_exact_sole_live_write phase same live sole ranges names births :
  bind phase same live sole ranges names births = Some BoundToAppend ->
  phase = WriteOnly /\ same = true /\ live = true /\ sole = true /\
  ranges = true /\ names = true /\ births = true.
Proof.
  destruct phase; cbn; try discriminate.
  destruct same, live, sole, ranges, names, births; cbn; try discriminate.
  intros _. repeat split; reflexivity.
Qed.

Theorem bound_or_joined_grant_cannot_be_bound_again same live sole ranges names births :
  bind BoundToAppend same live sole ranges names births = None /\
  bind AppendJoined same live sole ranges names births = None.
Proof. split; reflexivity. Qed.

Theorem unjoined_append_keeps_detached_selection_blocked : select BoundToAppend = false.
Proof. reflexivity. Qed.

Theorem expired_grant_cannot_join phase same exact : join phase same false exact = None.
Proof. destruct phase, same; reflexivity. Qed.

Theorem complete_exact_append_releases_original_grant :
  join BoundToAppend true true true = Some AppendJoined /\ select AppendJoined = true.
Proof. split; reflexivity. Qed.

(* The funded successor includes the zero stop; the detached interval
   includes both future metadata pages, even before either is written. *)
Theorem positioned_checkpoint_cannot_touch_detached offset end_ stop a_first a_end at_byte :
  end_ + stop <= a_first \/ a_end <= offset ->
  ~ ((offset <= at_byte /\ at_byte < end_ + stop) /\ (a_first <= at_byte /\ at_byte < a_end)).
Proof. lia. Qed.

Print Assumptions no_bind_without_the_exact_sole_live_write.
Print Assumptions bound_or_joined_grant_cannot_be_bound_again.
Print Assumptions unjoined_append_keeps_detached_selection_blocked.
Print Assumptions expired_grant_cannot_join.
Print Assumptions complete_exact_append_releases_original_grant.
Print Assumptions positioned_checkpoint_cannot_touch_detached.
