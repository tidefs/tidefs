(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering CompilerCorrectness.LoweringCorrectness.
Require Import FrameVerify SlotPort SlotIdentity SlotCycle SlotHold SlotRetire SlotStable ReceiptOrigin ReceiptLifetime BeatWrite EventCycle BeatHistory FlagHistory HashPair LeafStart RoundCycle RoundHistory InputPause ChunkCycle ParentCycle ParentHistory BlockStep ChunkStream.
Local Notation regs := (ContextEnv.(env_t) R).
Local Notation state := (ContextEnv.(env_t) (fun r => bits (width r))).
(* Absence of a second capture is stronger than observing equal register
   values: recapturing an identical command also starts a new lifetime. *)
Fixpoint no_start (s:regs) (h:list responder) := match h with [] => True | io::t =>
 no_start s t /\ event (run_ticks s t) io <> StartFrame end.
Lemma quiet_no_start s h : quiet_span s h -> no_start s h.
Proof. induction h as [|io t IH]; [exact (fun _=>I)|]. intros [Q E]. split;[now apply IH|rewrite E;discriminate]. Qed.
Lemma no_start_app s late early : no_start s early -> no_start (run_ticks s early) late -> no_start s (late++early).
Proof. induction late as [|io t IH];[auto|]. intros A [B E]. split;[exact (IH A B)|]. rewrite run_append. exact E. Qed.
Lemma command_retained s h : no_start s h -> cmd (run_ticks s h)=cmd s.
Proof. induction h as [|io t IH];[reflexivity|]. intros [N E]. exact (eq_trans (held_cmd _ _ E) (IH N)). Qed.
Local Opaque low_advance fire classify input load payload offer.
Lemma committed_sample r ports : did_capture r ports=true -> next_word r ports=payload (bus r ports).
Proof. unfold next_word,did_capture. destruct (fire r ports) as [l|] eqn:F;[|discriminate].
 destruct (fired_sample r ports l F) as (j & A & _). rewrite A. now intros ->. Qed.
Lemma loading_reply (r:state) word b : load r (sample_word word b)=true -> sample_word word b=b.
Proof. unfold sample_word. destruct (valid 259 b || valid 387 word); [rewrite release_no_load;discriminate|reflexivity]. Qed.
Lemma captured_pins (s:regs) io : event s io=StartFrame -> cmd (compiled_state s io)=payload (incoming s io).
Proof. intro E. pose proof (proj1 (event_capture _ _) E) as Cap. set (r:=lower_r s) in *. set (ports:=lower_sigma io) in *.
 assert (Load:load r (bus r ports)=true) by (unfold capture_tick,did_capture in Cap;fold r ports in Cap;destruct (fire r ports);[exact Cap|discriminate]).
 unfold cmd. rewrite circuit_cycle,low_cycle_word. refine (eq_trans (committed_sample r ports Cap) _).
 exact (f_equal payload (loading_reply r (offer r) (incoming s io) Load)). Qed.
Lemma packet_no_start (s:regs) p : phase s=Bits.of_nat 3 1 -> valid_packet s p -> no_start s (ticks (timing p)).
Proof. intros Ph (Before & L & Between & H & A & Six & F & Clean). set (t:=timing p) in *.
 destruct (input_pause_span false _ _ Ph Before) as [Lo Qlo]. destruct (compiled_low _ _ _ L (eq_trans (same_phase _ _ Lo) Ph)) as [_ Two].
 destruct (input_pause_span true _ _ Two Between) as [Hi Qhi]. destruct (compiled_leaf_start _ _ _ H (eq_trans (same_phase _ _ Hi) Two)) as (P & _ & _ & R & _).
 destruct (at_seventh _ _ P (f_equal (@Bits.to_N 3) R) A Six) as (Q & Last & I & _). destruct (finish_tick _ _ F Last I Clean) as [_ E].
 assert (First:no_start s (low_ticks t)) by (split;[exact (quiet_no_start _ _ Qlo)|change (event (low_ready s t) (low_io t) <> StartFrame);rewrite L;discriminate]).
 assert (Half:run_ticks s (before_high t++low_ticks t)=high_ready s t) by (rewrite run_append;reflexivity).
 assert (Both:no_start s (input_ticks t)).
 { split;[exact (no_start_app _ _ _ First (quiet_no_start _ _ Qhi))|rewrite Half,H;discriminate]. }
 apply no_start_app;[exact Both|]. apply quiet_no_start. cbn [input_ticks run_ticks]. rewrite Half. exact (conj Q E).
Qed.
Lemma stream_no_start ps : forall s, phase s=Bits.of_nat 3 1 -> accepted s ps -> (block_index s+N.of_nat (List.length ps)<=16)%N -> no_start s (stream_ticks ps).
Proof. induction ps as [|p ps IH];intros s Ph A B;[exact I|]. destruct A as [V Rest]. cbn [stream_ticks]. apply no_start_app;[exact (packet_no_start s p Ph V)|].
 destruct ps as [|p' ps];[exact I|]. assert (Body:(block_index s<15)%N) by (cbn [List.length] in B;lia).
 destruct (ordinary_segment _ _ _ _ V Ph Body) as (_ & Idx & P & _). apply IH;[exact P|exact Rest|].
 change (block_index (after s (timing p))+N.of_nat (List.length (p'::ps))<=16)%N. rewrite Idx. cbn [List.length] in B|-*. lia. Qed.
