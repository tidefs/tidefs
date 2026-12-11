(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
(* The four values are computed by the same scalar compressor at fixed
   unkeyed counters. Equality is on the complete freshly read chunk. *)
From Coq Require Import Lists.List Bool.Bool Arith.PeanoNat.
Import ListNotations.
Section Exact.
Context {Digest : Type} (chunk : nat -> list nat -> Digest).
Definition zero := repeat 0 1024.
Definition cv i bytes :=
  if list_eq_dec Nat.eq_dec bytes zero then chunk i zero else chunk i bytes.
Theorem exact_cv i bytes : cv i bytes = chunk i bytes.
Proof. unfold cv; destruct (list_eq_dec Nat.eq_dec bytes zero); congruence. Qed.
Context (parent : Digest -> Digest -> Digest) (root : Digest -> Digest -> Digest).
Theorem exact_sector a b c d :
  root (parent (cv 0 a) (cv 1 b)) (parent (cv 2 c) (cv 3 d)) =
  root (parent (chunk 0 a) (chunk 1 b)) (parent (chunk 2 c) (chunk 3 d)).
Proof. now repeat rewrite exact_cv. Qed.
End Exact.
Print Assumptions exact_sector.
