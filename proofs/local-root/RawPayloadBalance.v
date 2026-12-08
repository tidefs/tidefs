(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia.

(* Two eligible raw members in one tier, one payload copy. A fresh
   object charges both members for its strict receipt, then spends framed
   payload bytes on the member with more room. Compare unspent append credit,
   not logical usage or uncommitted claims. Costs and successful appends are
   assumptions; intervening other record types are not in this model. *)
Definition allocate a b receipt payload :=
  if b <=? a then (a - receipt - payload, b - receipt)
  else (a - receipt, b - receipt - payload).

Definition within a b bound := a <= b + bound /\ b <= a + bound.

Theorem one_payload_bounds_skew a b receipt payload bound :
  receipt <= a -> receipt <= b -> receipt + payload <= Nat.max a b ->
  within a b bound -> payload <= bound ->
  let '(a', b') := allocate a b receipt payload in within a' b' bound.
Proof.
  unfold allocate, within. intros A B Fits [X Y] Frame.
  destruct (b <=? a) eqn:E.
  - apply Nat.leb_le in E. rewrite Nat.max_l in Fits by lia. lia.
  - apply Nat.leb_gt in E. rewrite Nat.max_r in Fits by lia. lia.
Qed.

Theorem chosen_member_has_room a b receipt payload :
  receipt <= a -> receipt <= b -> receipt + payload <= Nat.max a b ->
  if b <=? a then receipt + payload <= a else receipt + payload <= b.
Proof.
  intros A B Fits. destruct (b <=? a) eqn:E.
  - apply Nat.leb_le in E. rewrite Nat.max_l in Fits by lia. exact Fits.
  - apply Nat.leb_gt in E. rewrite Nat.max_r in Fits by lia. exact Fits.
Qed.

(* Unlike a size-weighted choice, charging the more open tail never
   leaves less minimum append credit for the next shared receipt. *)
Definition allocate_other a b receipt payload :=
  if b <=? a then (a - receipt, b - receipt - payload)
  else (a - receipt - payload, b - receipt).

Theorem most_open_preserves_minimum_credit a b receipt payload :
  let '(a', b') := allocate a b receipt payload in
  let '(x, y) := allocate_other a b receipt payload in
  Nat.min x y <= Nat.min a' b'.
Proof.
  unfold allocate, allocate_other.
  destruct (b <=? a) eqn:E.
  - apply Nat.leb_le in E. apply Nat.min_glb.
    + eapply Nat.le_trans; [apply Nat.le_min_r|lia].
    + eapply Nat.le_trans; [apply Nat.le_min_r|lia].
  - apply Nat.leb_gt in E. apply Nat.min_glb.
    + eapply Nat.le_trans; [apply Nat.le_min_l|lia].
    + eapply Nat.le_trans; [apply Nat.le_min_l|lia].
Qed.

Print Assumptions one_payload_bounds_skew.
Print Assumptions chosen_member_has_room.
Print Assumptions most_open_preserves_minimum_credit.
