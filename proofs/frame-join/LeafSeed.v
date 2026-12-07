(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering PrimitiveProperties.
Require Import FrameVerify SlotStable.
(* Independent layout of the 16 little-endian u32 lanes before leaf round 0.
   Chunk and block are the engine indices, not assumed positions in a trace. *)
Definition blake_iv := Bits.of_N 256 0x5be0cd191f83d9ab9b05688c510e527fa54ff53a3c6ef372bb67ae856a09e667.
Definition iv_prefix := Bits.of_N 128 0xa54ff53a3c6ef372bb67ae856a09e667.
Definition pack_seed (cv:bits 256) (iv4:bits 128) (ctrlo ctrhi len flags:bits 32) : bits 512 :=
 vect_app (vect_app (vect_app (vect_app (vect_app cv iv4) ctrlo) ctrhi) len) flags.
Definition leaf_flags (block:N) := if N.eqb block 0 then 1%N else if N.eqb block 15 then 2%N else 0%N.
Definition leaf_seed chunk block cv := pack_seed (if N.eqb block 0 then blake_iv else cv) iv_prefix
 (Bits.of_N 32 chunk) (Bits.zeroes 32) (Bits.of_N 32 64) (Bits.of_N 32 (leaf_flags block)).
Definition first_block (b:bits 4) := eq_word b (Bits.of_nat 4 0).
Definition last_block (b:bits 4) := eq_word b (Bits.of_nat 4 15).
Definition wired_flags b := Bits.extend_end (vect_app (Ob~(first_block b)) (Ob~(last_block b))) 32 false.
Definition wired_seed (c:bits 2) (b:bits 4) cv := pack_seed (if first_block b then blake_iv else cv)
 (Bits.slice 0 128 blake_iv) (Bits.extend_end c 32 false) (Bits.zeroes 32) (Bits.of_N 32 64) (wired_flags b).
Lemma counter_lane (c:bits 2) : Bits.extend_end c 32 false = Bits.of_N 32 (Bits.to_N c).
Proof. destruct c as [a [b []]]. destruct a,b; reflexivity. Qed.
Lemma first_lane (b:bits 4) : first_block b = N.eqb (Bits.to_N b) 0.
Proof. destruct b as [a [b [c [d []]]]]. destruct a,b,c,d; reflexivity. Qed.
Lemma flags_lane (b:bits 4) : wired_flags b = Bits.of_N 32 (leaf_flags (Bits.to_N b)).
Proof. destruct b as [a [b [c [d []]]]]. destruct a,b,c,d; reflexivity. Qed.
Lemma leaf_wiring c b cv : wired_seed c b cv = leaf_seed (Bits.to_N c) (Bits.to_N b) cv.
Proof. unfold wired_seed,leaf_seed. now rewrite counter_lane,first_lane,flags_lane. Qed.
