(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Lia List.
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

(* The stripe writer visits chunks of a fixed width in order. The slice
   iterator provides an empty chunk after input is exhausted. Each output
   copies the available prefix and fills its remaining positions with zero. *)
Definition stripe_column (payload : list nat) (width index : nat) : list nat :=
  let chunk := firstn width (skipn (index * width) payload) in
  chunk ++ repeat 0 (width - length chunk).

Theorem stripe_column_width_and_prefix payload width index :
  length (stripe_column payload width index) = width /\
  firstn (length (firstn width (skipn (index * width) payload)))
    (stripe_column payload width index) = firstn width (skipn (index * width) payload).
Proof.
  unfold stripe_column.
  split.
  - rewrite length_app, repeat_length, length_firstn. lia.
  - now rewrite firstn_app, firstn_all, Nat.sub_diag, app_nil_r.
Qed.

Theorem stripe_column_past_end_is_zero payload width index :
  length payload <= index * width ->
  stripe_column payload width index = repeat 0 width.
Proof.
  intros past_end. unfold stripe_column.
  rewrite skipn_all2 by exact past_end.
  now rewrite firstn_nil, Nat.sub_0_r.
Qed.

Print Assumptions stripe_column_width_and_prefix.
Print Assumptions stripe_column_past_end_is_zero.
