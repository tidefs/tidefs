(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* One Pool selector chooses the root. A verified root identifies both the
   exact logical references and the physical births that remain occupied.
   Assume data and metadata verification, and terminal exclusion by the
   current member owner; this model does not implement any of those. *)
Record body := Body { address : nat; birth : nat }.
Record root := Root { mappings : list body; retained : list body; occupied : list body }.
Definition covers r := forall b, In b (mappings r ++ retained r) -> In b (occupied r).
Definition recover (old new : root) (selected verified : bool) :=
  if selected then if verified then Some new else None else Some old.
Definition free_address r offset := forall b, In b (occupied r) -> address b <> offset.

Theorem no_half_transition old new verified : recover old new false verified = Some old.
Proof. reflexivity. Qed.

Theorem damaged_selected_state_never_falls_back old new : recover old new true false = None.
Proof. reflexivity. Qed.

Theorem retained_body_cannot_be_reissued old new visible offset :
  recover old new true true = Some visible -> covers new -> free_address visible offset ->
  forall b, address b = offset -> ~ In b (retained new).
Proof.
  intros H C F b E R. inversion H; subst. apply (F b); [apply C, in_or_app; auto|reflexivity].
Qed.

Theorem released_address_changes_birth offset old next : old < next -> Body offset old <> Body offset next.
Proof. intros H E. inversion E. lia. Qed.

(* The raw append geometry and the group are disjoint, independent of how
   many roots refer to the group. Releasing a body never changes geometry. *)
Definition excludes lo hi start stop := stop <= lo \/ hi <= start.
Theorem ordinary_window_cannot_touch_group lo hi start stop offset :
  excludes lo hi start stop -> lo <= offset < hi -> ~ (start <= offset < stop).
Proof. unfold excludes. lia. Qed.

Print Assumptions no_half_transition.
Print Assumptions damaged_selected_state_never_falls_back.
Print Assumptions retained_body_cannot_be_reissued.
Print Assumptions released_address_changes_birth.
Print Assumptions ordinary_window_cannot_touch_group.
