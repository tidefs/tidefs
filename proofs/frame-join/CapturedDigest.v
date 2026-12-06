(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering.
Require Import FrameVerify SlotIdentity SlotRetire ReceiptOrigin ReceiptLifetime CommandStream BeatWrite EventCycle BeatHistory HashPair LeafStart RoundCycle ChunkStream FrameBegin FrameDigest FrameWordsDigest.
Local Notation regs := (ContextEnv.(env_t) R).
Lemma words_after_capture (s:regs) io h : event s io=StartFrame -> frame_words s (h ++ [io])=frame_words (compiled_state s io) h.
Proof. intro Start. induction h as [|j h IH]; cbn [app frame_words run_ticks]; [now rewrite Start|]. rewrite run_append,IH. reflexivity. Qed.
(* Both the digest and its input below are observations of the same compiled
   trace, including capture. The digest function takes no timing witness. *)
Theorem captured_frame_digest (s:regs) io a b c d left right root : event s io=StartFrame -> valid_command s io ->
 let fresh := compiled_state s io in supplied fresh a b -> let p := pair_end fresh a b in completes p left ->
 let mid := compressed p left in supplied mid c d -> let q := pair_end mid c d in completes q right -> let r := compressed q right in completes r root ->
 let trace := frame_ticks a b c d left right root ++ [io] in let held := run_ticks s trace in let ws := rev (frame_words s trace) in
 List.length ws = 128 /\ phase held = Bits.of_nat 3 4 /\ digest_words ws = Some (chain held) /\ cmd held = payload (incoming s io).
Proof. intros Start Good fresh AB p L mid CD q R r Z trace held ws.
 destruct (compiled_frame_begin _ _ Start Good) as (P & B & C). destruct (full_frame fresh a b c d left right root P B C AB L CD R Z) as (Hold & CV & W & NoStart).
 destruct AB as (La & Lb & _). destruct CD as (Lc & Ld & _).
 assert (H:held=run_ticks fresh (frame_ticks a b c d left right root)) by (unfold held,trace;apply run_append).
 assert (Words:ws=wire_words a ++ wire_words b ++ wire_words c ++ wire_words d).
 { unfold ws,trace. rewrite words_after_capture by exact Start. fold fresh. now rewrite W,rev_involutive. }
 rewrite Words,H. split;[rewrite !length_app,!wire_count,La,Lb,Lc,Ld; reflexivity|]. split;[exact Hold|]. split;[rewrite CV;exact (decode_four_chunks _ _ _ _ La Lb Lc Ld)|].
 exact (eq_trans (command_retained fresh _ NoStart) (captured_pins s io Start)). Qed.
