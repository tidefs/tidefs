(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering PrimitiveProperties.
Require Import MessageSchedule.
(* A word-level BLAKE3 round, with explicit column and diagonal tuples.
   No compiler actions, register projections, or generated lane indices. *)
Definition u32 := bits 32.
Definition join4 (a b c d:u32) : bits 128 := vect_app (vect_app (vect_app a b) c) d.
Definition right {hi lo} (v:bits (lo+hi)) := vect_app (Bits.slice hi lo v) (Bits.slice 0 hi v).
Definition quarter (a b c d x y:u32) :=
 let a := Bits.plus (Bits.plus a b) x in
 let d := @right 16 16 (Bits.xor d a) in
 let c := Bits.plus c d in
 let b := @right 12 20 (Bits.xor b c) in
 let a := Bits.plus (Bits.plus a b) y in
 let d := @right 8 24 (Bits.xor d a) in
 let c := Bits.plus c d in
 let b := @right 7 25 (Bits.xor b c) in join4 a b c d.
Definition group (s m:bits 512) a b c d x y := quarter (lane s a) (lane s b) (lane s c) (lane s d) (lane m x) (lane m y).
Definition row (r:nat) (a b c d:bits 128) := [Bits.slice (32*r) 32 a; Bits.slice (32*r) 32 b; Bits.slice (32*r) 32 c; Bits.slice (32*r) 32 d].
Definition matrix (words:list u32) : bits 512 := pack_words (fun i => List.nth i words (Bits.zeroes 32)) 16.
Definition columns s m :=
 let a := group s m 0 4 8 12 0 1 in let b := group s m 1 5 9 13 2 3 in
 let c := group s m 2 6 10 14 4 5 in let d := group s m 3 7 11 15 6 7 in
 matrix (row 0 a b c d ++ row 1 a b c d ++ row 2 a b c d ++ row 3 a b c d).
Definition diagonals s m :=
 let a := group s m 0 5 10 15 8 9 in let b := group s m 1 6 11 12 10 11 in
 let c := group s m 2 7 8 13 12 13 in let d := group s m 3 4 9 14 14 15 in
 matrix (row 0 a b c d ++ row 1 d a b c ++ row 2 c d a b ++ row 3 b c d a).
Definition mix_round s m := diagonals (columns s m) m.
(* Bit zero is the first list element. This states the rotate operation
   independently of the gateware's concatenate and slice expression. *)
Lemma right_bits hi lo (v:bits (lo+hi)) : vect_to_list (@right hi lo v) =
 skipn hi (vect_to_list v) ++ firstn hi (vect_to_list v).
Proof. unfold right. rewrite vect_to_list_app,!SlotPort.slice_list by lia. cbn [skipn].
 rewrite firstn_all2 by (rewrite length_skipn, vect_to_list_length; lia). reflexivity. Qed.
Lemma wrapping_add (x y:u32) : Bits.to_N (Bits.plus x y) = ((Bits.to_N x + Bits.to_N y) mod 2^32)%N.
Proof. exact (@Bits.to_N_plus 32 x y). Qed.
