(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia.

(* Two equal-geometry raw members in one tier, one payload copy. A fresh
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
