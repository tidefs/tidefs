(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Lia.
Import ListNotations.

(* Linux comm has 15 visible bytes. Names already admitted for display are
   ASCII; the full identity for owner routing is independent of the label. *)
Definition prefix : list nat := [116; 105; 100; 101; 102; 115; 100; 32].
Definition owner_label name := firstn 15 (prefix ++ name).

Theorem short_owner_label_is_exact name :
  length name <= 7 -> owner_label name = prefix ++ name.
Proof.
  intros H; unfold owner_label; apply firstn_all2.
  rewrite length_app; simpl; lia.
Qed.

Theorem comm_label_fits name : length (owner_label name) <= 15.
Proof. unfold owner_label; rewrite length_firstn; apply Nat.le_min_l. Qed.
