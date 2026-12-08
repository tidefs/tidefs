(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List.
Section Parity.
  Context {Byte : Type}.
  Variable combine : nat -> Byte.
  (* Coefficients and selected input columns do not change between jobs.
     A worker computes a disjoint window of the same output positions. *)
  Theorem joined_positions_keep_parity left right :
    map combine (left ++ right) = map combine left ++ map combine right.
  Proof. apply map_app. Qed.
  Theorem joined_windows_keep_all_positions start left right :
    map combine (seq start (left + right)) =
    map combine (seq start left) ++ map combine (seq (start + left) right).
  Proof. rewrite seq_app. apply joined_positions_keep_parity. Qed.
End Parity.
