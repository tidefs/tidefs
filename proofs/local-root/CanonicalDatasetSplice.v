(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import List Arith Lia.
Import ListNotations.

(* Rows are the already checked fixed-width dataset wire, including the
   file reservation. An edit changes an entire row. Bytes outside the
   replacement need no reinterpretation but are still part of the image. *)
Section Splice.
Variable Row Byte : Type.
Variable encode : Row -> list Byte.
Variable width : nat.
Hypothesis bound : forall r, length (encode r) = width.
Definition image (rows : list Row) := flat_map encode rows.
Lemma image_size rows : length (image rows) = length rows * width.
Proof. unfold image. induction rows as [|r tail IH]; simpl; auto.
  rewrite app_length, bound, IH. reflexivity. Qed.
Definition piece (row : option Row) := match row with Some r => [r] | None => [] end.
Theorem ordered_splice l previous next r :
  firstn (length l * width) (image (l ++ piece previous ++ r)) ++
  image (piece next) ++ skipn (length (l ++ piece previous) * width) (image (l ++ piece previous ++ r))
  = image (l ++ piece next ++ r).
Proof.
  rewrite <- (image_size l), <- (image_size (l ++ piece previous)).
  unfold image. repeat rewrite flat_map_app.
  rewrite firstn_app, firstn_all, Nat.sub_diag. simpl. rewrite app_nil_r.
  rewrite app_assoc with (l := flat_map encode l) (m := flat_map encode (piece previous)).
  rewrite skipn_app, skipn_all, Nat.sub_diag. simpl. reflexivity.
Qed.
Theorem point_replacement l old new r :
  length (image (l ++ old :: r)) = length (image (l ++ new :: r)).
Proof. rewrite !image_size, !app_length. reflexivity. Qed.
Theorem no_hidden_row l r row :
  nth_error (l ++ row :: r) (length l) = Some (row : Row).
Proof. rewrite nth_error_app2 by lia. rewrite Nat.sub_diag. reflexivity. Qed.
End Splice.
Print Assumptions ordered_splice.
Print Assumptions point_replacement.
Print Assumptions no_hidden_row.
