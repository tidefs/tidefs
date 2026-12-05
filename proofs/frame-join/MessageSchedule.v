(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering PrimitiveProperties.
Require Import FrameVerify SlotPort SlotIdentity SlotStable.
(* Reference message schedule: each output lane selects one old u32 lane.
   No reads of the bus, round counter, or gateware permutation expression. *)
Definition lane (m:bits 512) i := Bits.slice (32*i) 32 m.
Definition sigma := [2;6;3;10;7;0;4;13;1;11;12;5;9;14;15;8].
Fixpoint span n := match n with 0 => 0 | S k => span k + 32 end.
Fixpoint pack_words (f:nat -> bits 32) n : bits (span n) := match n with
 | 0 => Ob | S k => vect_app (pack_words f k) (f k) end.
Definition permuted m := pack_words (fun i => lane m (List.nth i sigma 0)) 16.
Lemma span_exact n : span n = 32*n. Proof. induction n; cbn [span]; lia. Qed.
Lemma packed_lane f n i : i<n -> Bits.slice (32*i) 32 (pack_words f n) = f i.
Proof. induction n as [|n IH]; intro B; [lia|]. cbn [pack_words]. destruct (Nat.eq_dec i n) as [->|N].
 - rewrite <- (span_exact n). exact (@slice_concat_r (span n) 32 (pack_words f n) (f n)).
 - rewrite (@front_bits (span n) 32 _ _ (32*i) 32) by (rewrite span_exact; lia). apply IH; lia. Qed.
Lemma permutation_lane m i : i<16 -> lane (permuted m) i = lane m (List.nth i sigma 0).
Proof. intro I. exact (packed_lane _ 16 i I). Qed.
