(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering PrimitiveProperties.
Require Import FrameVerify SlotPort SlotIdentity SlotStable ReceiptWrite BeatWrite BeatHistory.
Local Notation state := (ContextEnv.(env_t) (fun r => bits (width r))).
Definition pack_hash (w:bits 256) (stop start accept:bool) :=
 vect_app (vect_app (vect_app (vect_app w (Ob~0)) (Ob~accept)) (Ob~start)) (Ob~stop).
Lemma hash_fields w stop start accept : let v := pack_hash w stop start accept in
 valid 259 v = stop /\ valid 258 v = start /\ valid 257 v = accept /\ Bits.slice 0 256 v = w.
Proof. cbv zeta. unfold pack_hash,valid. rewrite (@slice_concat_r 259 1).
 rewrite (@front_bits 259 1 _ _ 258 1),(@slice_concat_r 258 1) by lia.
 rewrite (@front_bits 259 1 _ _ 257 1),(@front_bits 258 1 _ _ 257 1),(@slice_concat_r 257 1) by lia.
 rewrite (@front_bits 259 1 _ _ 0 256),(@front_bits 258 1 _ _ 0 256),(@front_bits 257 1 _ _ 0 256),(@slice_concat_l 256 1) by lia.
 repeat split; reflexivity. Qed.
Definition issued (s:state) (b:bits 1726) := beat_ready s && valid 257 b.
Definition starting (s:state) (b:bits 1726) := open_slot s && valid 258 b.
Definition stop_hash (s:state) b := (addressed_abort s b || (starting s b && invalid_start b)) || (issued s b && wrong_beat s b).
Definition hash_input (s:state) b := pack_hash (Bits.slice 0 256 b) (stop_hash s b) (starting s b) (issued s b).
Lemma on_data (s:state) b w : classify s b = Data w ->
 valid 259 b = false /\ stop_hash s b = false /\ issued s b = true /\ w = Bits.slice 0 256 b.
Proof. unfold classify. destruct (valid 259 b) eqn:R, (addressed_abort s b) eqn:A, (open_slot s && valid 258 b) eqn:S; try discriminate.
 destruct ((beat_ready s && valid 257 b) && negb (wrong_beat s b)) eqn:T; try discriminate.
 apply Bool.andb_true_iff in T as [Ready Good]. apply Bool.negb_true_iff in Good.
 intros [= <-]. unfold stop_hash,starting,issued. rewrite A,S,Ready,Good. auto.
Qed.
