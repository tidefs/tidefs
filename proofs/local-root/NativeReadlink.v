(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List.
Import ListNotations.

(* The caller has already checked ordinary graph binding and physical
   receipt/content authentication. An abstract dense extent covers the
   exact inode size. No C string is accepted from storage as-is. *)
Definition admit (readonly link checked dense : bool) (size : nat)
                 (bytes : list nat) : option (list nat) :=
  if readonly && link && checked && dense && (0 <? size) && (size <=? 4095) &&
     (size =? length bytes) && negb (existsb (Nat.eqb 0) bytes)
  then Some (bytes ++ [0]) else None.

Theorem no_writable_symlink_admission link checked dense size bytes :
  admit false link checked dense size bytes = None.
Proof. reflexivity. Qed.

Theorem no_unchecked_or_sparse_target ro kind size bytes :
  admit ro kind false true size bytes = None /\
  admit ro kind true false size bytes = None.
Proof. now destruct ro, kind. Qed.

Theorem returned_link_is_exact ro kind checked dense size bytes emitted :
  admit ro kind checked dense size bytes = Some emitted ->
  emitted = bytes ++ [0] /\ length bytes = size /\ ~ In 0 bytes.
Proof.
  unfold admit.
  destruct (_ && _) eqn:E; [|discriminate]. intros H; inversion H.
  apply andb_true_iff in E as [E Z].
  apply andb_true_iff in E as [_ L]. apply Nat.eqb_eq in L.
  repeat split; try congruence.
  apply negb_true_iff in Z. intros Hin.
  assert (existsb (Nat.eqb 0) bytes = true) as Y.
  { apply existsb_exists. exists 0. now split. }
  congruence.
Qed.

Theorem no_embedded_terminator ro kind checked dense size before after :
  admit ro kind checked dense size (before ++ 0 :: after) = None.
Proof.
  unfold admit. rewrite existsb_app. simpl. rewrite orb_true_r.
  rewrite andb_false_r. reflexivity.
Qed.

Print Assumptions no_writable_symlink_admission.
Print Assumptions no_unchecked_or_sparse_target.
Print Assumptions returned_link_is_exact.
Print Assumptions no_embedded_terminator.
