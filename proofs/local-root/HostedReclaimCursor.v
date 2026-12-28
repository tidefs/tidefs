(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

(* Authenticated head, page transcript, verified entries. A successful
   member response is evidence for just one cursor position. *)
Module HostedReclaimCursor.
Record Position := { root : nat; page : nat; pass : bool; birth : nat }.
Definition same (a b : Position) :=
  (root a =? root b) && (page a =? page b) && Bool.eqb (pass a) (pass b) && (birth a =? birth b).
Definition adopt (cursor live : Position) (read_ok full_digest page_match : bool) :=
  same cursor live && read_ok && (if pass cursor then full_digest && page_match else true).
Theorem exact a b good digest leaf : adopt a b good digest leaf = true -> a = b.
Proof.
  destruct a as [x i p h], b as [y j q k]. unfold adopt, same. simpl.
  rewrite !andb_true_iff, !Nat.eqb_eq. intros [[[[[X Y] E] Z] _] _].
  subst. now destruct p, q; try discriminate.
Qed.
Theorem no_entry_before_digest a b good leaf : pass a = true -> adopt a b good false leaf = false.
Proof. unfold adopt. intros ->. now rewrite andb_false_r. Qed.
Theorem busy_is_not_progress a b d m : adopt a b false d m = false.
Proof. unfold adopt. now rewrite andb_false_r. Qed.
Print Assumptions exact.
Print Assumptions no_entry_before_digest.
Print Assumptions busy_is_not_progress.
End HostedReclaimCursor.
