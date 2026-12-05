(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering CompilerCorrectness.LoweringCorrectness.
Require Import FrameVerify SlotIdentity SlotCycle SlotHold SlotRetire SlotStable ReceiptLifetime BeatWrite EventCycle BeatHistory HashLoadTree HashLoad HashCycle.
Local Notation regs := (ContextEnv.(env_t) R).
Definition phase (s:regs) := s.[hphase].
Definition saved_low (s:regs) := s.[Hash FrameHash.LowBeat].
Definition message (s:regs) := s.[Hash FrameHash.Message].
Local Opaque low_advance fire classify projected low_plan msg_plan phase_plan.
Lemma data_commit (s:regs) io w h pl v : hash_plan_of h _ _ low_advance = pl -> load_reg h = true -> event s io = Data w ->
 (forall b, classify (lower_r s) b = Data w -> projected h (lower_r s) b pl None = Some v) -> (compiled_state s io).[Hash h] = v.
Proof. intros Tree Load Data Select. rewrite (compiled_load _ _ _ _ Tree Load). cbv zeta. unfold event,tick_event in Data.
 destruct (fire (lower_r s) (lower_sigma io)); [rewrite (Select _ Data); reflexivity|discriminate]. Qed.
Lemma compiled_low (s:regs) io w : event s io = Data w -> phase s = Bits.of_nat 3 1 -> let next := compiled_state s io in
 saved_low next = w /\ phase next = Bits.of_nat 3 2.
Proof. intros D P. pose proof (eq_trans (lower_r_eqn s hphase) P) as H. split.
 - apply (data_commit _ _ _ _ _ _ low_tree eq_refl D). intros b C. exact (low_store _ _ _ _ C H).
 - apply (data_commit _ _ _ _ _ _ phase_tree eq_refl D). intros b C. exact (low_phase _ _ _ _ C H).
Qed.
Lemma compiled_high (s:regs) io w : event s io = Data w -> phase s = Bits.of_nat 3 2 -> let next := compiled_state s io in
 message next = vect_app (saved_low s) w /\ phase next = Bits.of_nat 3 3.
Proof. intros D P. pose proof (eq_trans (lower_r_eqn s hphase) P) as H. split.
 - apply (data_commit _ _ _ _ _ _ msg_tree eq_refl D). intros b C. refine (eq_trans (high_message _ _ _ _ C H) _).
   exact (f_equal (fun v => Some (vect_app v w)) (lower_r_eqn s (Hash FrameHash.LowBeat))).
 - apply (data_commit _ _ _ _ _ _ phase_tree eq_refl D). intros b C. exact (high_phase _ _ _ _ C H).
Qed.
Lemma quiet_low (s:regs) io : event s io = Quiet -> saved_low (compiled_state s io) = saved_low s.
Proof. intro Q. unfold saved_low. rewrite (compiled_load _ _ _ _ low_tree eq_refl). cbv zeta. unfold event,tick_event in Q.
 destruct (fire (lower_r s) (lower_sigma io)); [rewrite low_hold by (intros w; rewrite Q; discriminate)|]; exact (lower_r_eqn s (Hash FrameHash.LowBeat)). Qed.
(* Histories are newest first, as in frame_words and run_ticks. *)
Fixpoint quiet_span (s:regs) (h:list responder) := match h with [] => True | io::t =>
 quiet_span s t /\ event (run_ticks s t) io = Quiet end.
Lemma quiet_saved s t : quiet_span s t -> saved_low (run_ticks s t) = saved_low s.
Proof. induction t as [|io t IH]; [reflexivity|]. intros [Span Q]. exact (eq_trans (quiet_low _ _ Q) (IH Span)). Qed.
Theorem compiled_block_pair (s:regs) i j lo hi : phase s = Bits.of_nat 3 1 -> event s i = Data lo ->
 let half := compiled_state s i in event half j = Data hi -> let next := compiled_state half j in
 message next = vect_app lo hi /\ phase next = Bits.of_nat 3 3.
Proof. intros P L half H. destruct (compiled_low _ _ _ L P) as [Saved Two].
 destruct (compiled_high half j hi H Two) as [Block Three]. split; [exact (eq_trans Block (f_equal (fun v => vect_app v hi) Saved))|exact Three]. Qed.
Theorem compiled_block_after_wait (s:regs) i gap j lo hi : phase s = Bits.of_nat 3 1 -> event s i = Data lo ->
 let half := compiled_state s i in quiet_span half gap -> let ready := run_ticks half gap in phase ready = Bits.of_nat 3 2 ->
 event ready j = Data hi -> let next := compiled_state ready j in message next = vect_app lo hi /\ phase next = Bits.of_nat 3 3.
Proof. intros P L half Gap ready Two H. destruct (compiled_low _ _ _ L P) as [Saved _].
 destruct (compiled_high ready j hi H Two) as [Block Three]. split; [|exact Three].
 exact (eq_trans Block (f_equal (fun v => vect_app v hi) (eq_trans (quiet_saved _ _ Gap) Saved))). Qed.
