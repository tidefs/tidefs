(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Lia.

Inductive phase := Unpaid | Planned | Transferring | Rejoining | Delivering | Released.
Definition charged (p : phase) (bytes : nat) : nat :=
  match p with Planned | Transferring | Rejoining | Delivering => bytes | _ => 0 end.
Definition admit limit used bytes := Nat.leb (used + bytes) limit.

Theorem no_unpaid_transfer p bytes :
  p = Transferring -> charged p bytes = bytes.
Proof. intros ->. reflexivity. Qed.

Theorem busy_rejoin_and_delivery_hold_the_same_charge bytes :
  charged Rejoining bytes = charged Delivering bytes /\
  charged Rejoining bytes = charged Transferring bytes.
Proof. split; reflexivity. Qed.

Theorem cancellation_releases_original_charge p used bytes :
  charged p bytes = bytes ->
  (used + charged p bytes) - bytes = used + charged Released bytes.
Proof. intro H. simpl. lia. Qed.

Theorem sibling_reservation_cannot_exceed_import_limit limit used a b :
  admit limit used a = true -> admit limit (used + charged Rejoining a) b = true ->
  used + a + b <= limit.
Proof. intros _ H. unfold admit in H. simpl in H. now apply Nat.leb_le in H. Qed.

Print Assumptions no_unpaid_transfer.
Print Assumptions busy_rejoin_and_delivery_hold_the_same_charge.
Print Assumptions cancellation_releases_original_charge.
Print Assumptions sibling_reservation_cannot_exceed_import_limit.
