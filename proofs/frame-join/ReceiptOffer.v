(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering PrimitiveProperties CompilerCorrectness.LoweringCorrectness.
Require Import FrameVerify SlotPort SlotIdentity SlotCycle SlotHold SlotRetire SlotStable SlotVerdict ReceiptWrite ReceiptCycle ReceiptOrigin ReceiptLifetime BeatWrite EventCycle BeatCount BeatHistory FrameFlags FlagCycle FlagHistory HashPair LeafStart RoundCycle LateReceipt HeldDigest StopFlags SlotProgress.
Local Notation regs := (ContextEnv.(env_t) R).
Local Notation state := (ContextEnv.(env_t) (fun r => bits (width r))).
Definition awaiting (r:state) := completed r=true /\ verdict_word r=Bits.of_nat 3 0 /\ valid 816 r.[Command]=true.
Lemma held_result_pin (r:state) : r.[hphase]=Bits.of_nat 3 4 -> valid 387 (offer r)=terminal r.
Proof. intro P. assert (I:open_slot r=false) by (unfold open_slot;rewrite P;change (negb (stopped r) && false=false);apply Bool.andb_false_r).
 now rewrite port_held_bit,status_select,I,busy_layout,layout_held. Qed.
Lemma pending_verdict (r:state) : r.[hphase]=Bits.of_nat 3 4 -> valid 387 (offer r)=false -> awaiting r.
Proof. intros P I. rewrite (held_result_pin r P) in I. unfold terminal in I. apply Bool.orb_false_iff in I as [S N]. apply Bool.orb_false_iff in S as [S _].
 assert (C:completed r=true) by (unfold completed,phase_is;rewrite S,P;reflexivity).
 unfold checked_word in N. rewrite C in N. cbn [andb] in N. apply Bool.orb_false_iff in N as [M V]. unfold mismatch in V.
 apply Bool.negb_false_iff in M,V. apply eq_word_iff in V. exact (conj C (conj V M)). Qed.
Lemma ready_pins (r:state) : awaiting r -> valid 387 (offer r)=Bits.single r.[ReceiptSeen] /\ valid 390 (offer r)=Bits.single r.[ReceiptSeen].
Proof. intros (C & V & M). pose proof C as S. unfold completed in S. apply Bool.andb_true_iff in S as [S P]. apply Bool.negb_true_iff in S. unfold phase_is in P. apply eq_word_iff in P.
 assert (Stable:stable r=Bits.single r.[ReceiptSeen]) by (unfold stable,checked_word;now rewrite C,V,M).
 rewrite stable_pin,Stable,(held_result_pin r P). split;[|reflexivity]. unfold terminal,checked_word,mismatch. rewrite C,S,Stable,V,M. now rewrite Bool.orb_false_r. Qed.
Lemma awaiting_from_same_inputs (pre post:state) :
 post.[hphase]=pre.[hphase] ->
 post.[(Hash FrameHash.CV)]=pre.[(Hash FrameHash.CV)] ->
 post.[Command]=pre.[Command] ->
 post.[BadSize]=pre.[BadSize] ->
 post.[Refused]=pre.[Refused] ->
 post.[Aborted]=pre.[Aborted] ->
 post.[Beats]=pre.[Beats] ->
 post.[BadHeader]=pre.[BadHeader] ->
 post.[BadPadding]=pre.[BadPadding] -> awaiting pre -> awaiting post.
Proof. intros P CV C B R A N H D. unfold awaiting,completed,stopped,verdict_word,phase_is,excessive,wrong_kind,byte_count,expected,field.
 now rewrite P,CV,C,B,R,A,N,H,D. Qed.
Local Opaque compiled_state lower_r offer event fire.
Lemma held_verdict (s:regs) io : let r:=lower_r s in let b:=bus r (lower_sigma io) in phase s=Bits.of_nat 3 4 -> valid 259 b=false -> addressed_abort r b=false -> awaiting r -> awaiting (lower_r (R:=FrameVerify.R) (compiled_state s io)).
Proof. intros r b P R A Good. set (n:=compiled_state s io). set (rn:=lower_r (R:=FrameVerify.R) n).
 destruct (held_tick s io P (fun _=>conj R A)) as (Ph & CV & Q). destruct (clean_stop_flags s io (eq_trans (lower_r_eqn s hphase) P) R A) as (Size & Refuse & Abort).
 pose proof (held_cmd s io ltac:(rewrite Q;discriminate)) as Word.
 pose proof (compiled_count s io) as Count. pose proof (compiled_header s io) as Header. pose proof (compiled_padding s io) as Pad.
 change (n.[Beats]=match counter_write r (event s io) None with Some v=>v|None=>r.[Beats] end) in Count.
 change (n.[BadHeader]=match flag_write FrameCheck.header_error r (event s io) None with Some v=>v|None=>r.[BadHeader] end) in Header.
 change (n.[BadPadding]=match flag_write FrameCheck.padding_error r (event s io) None with Some v=>v|None=>r.[BadPadding] end) in Pad.
 rewrite Q in Count,Header,Pad. cbn [counter_write flag_write] in Count,Header,Pad.
 assert (HPh:rn.[hphase]=r.[hphase]) by exact (eq_trans (lower_r_eqn (R:=FrameVerify.R) n hphase) (eq_trans Ph (eq_sym (lower_r_eqn s hphase)))).
 assert (HCV:rn.[(Hash FrameHash.CV)]=r.[(Hash FrameHash.CV)]) by exact (eq_trans (lower_r_eqn (R:=FrameVerify.R) n (Hash FrameHash.CV)) (eq_trans CV (eq_sym (lower_r_eqn s (Hash FrameHash.CV))))).
 assert (HWord:rn.[Command]=r.[Command]) by exact (eq_trans (lower_r_eqn (R:=FrameVerify.R) n Command) (eq_trans Word (eq_sym (lower_r_eqn s Command)))).
 assert (HSize:rn.[BadSize]=r.[BadSize]) by exact (eq_trans (lower_r_eqn (R:=FrameVerify.R) n BadSize) (eq_trans Size (eq_sym (lower_r_eqn s BadSize)))).
 assert (HRefuse:rn.[Refused]=r.[Refused]) by exact (eq_trans (lower_r_eqn (R:=FrameVerify.R) n Refused) (eq_trans Refuse (eq_sym (lower_r_eqn s Refused)))).
 assert (HAbort:rn.[Aborted]=r.[Aborted]) by exact (eq_trans (lower_r_eqn (R:=FrameVerify.R) n Aborted) (eq_trans Abort (eq_sym (lower_r_eqn s Aborted)))).
 assert (HCount:rn.[Beats]=r.[Beats]) by exact (eq_trans (lower_r_eqn (R:=FrameVerify.R) n Beats) Count).
 assert (HHeader:rn.[BadHeader]=r.[BadHeader]) by exact (eq_trans (lower_r_eqn (R:=FrameVerify.R) n BadHeader) Header).
 assert (HPad:rn.[BadPadding]=r.[BadPadding]) by exact (eq_trans (lower_r_eqn (R:=FrameVerify.R) n BadPadding) Pad).
 exact (awaiting_from_same_inputs r rn HPh HCV HWord HSize HRefuse HAbort HCount HHeader HPad Good).
Qed.
Lemma no_result_runs w b : valid 387 w=false -> backpressure w b=false.
Proof. unfold backpressure. now intros ->. Qed.
Lemma sampled_clean (r:state) a b : a=b -> valid 259 b=false -> addressed_abort r b=false -> valid 259 a=false /\ addressed_abort r a=false.
Proof. now intros ->. Qed.
Lemma receipt_match_pins (r:state) b : receipt_matches r b=true <-> valid 1212 b=true /\ valid 816 r.[Command]=true /\ Bits.slice 1213 512 b=command_record r.
Proof. unfold receipt_matches. rewrite !Bool.andb_true_iff,eq_word_iff. tauto. Qed.
Lemma same_when_true (a b:bool) : (a=true <-> b=true) -> a=b.
Proof. destruct a,b;intuition discriminate. Qed.
(* Neither a successful next offer nor a scheduler step is a premise. The
   previous result-valid pin is low; spurious take, start and beat are free. *)
Theorem late_receipt_offer (s:regs) io : let r:=lower_r s in let incoming_:=incoming s io in
 phase s=Bits.of_nat 3 4 -> valid 387 (offer r)=false -> valid 259 incoming_=false -> addressed_abort r incoming_=false ->
 let n:=lower_r (R:=FrameVerify.R) (compiled_state s io) in let hit:=receipt_matches r incoming_ in
 valid 387 (offer n)=hit /\ valid 390 (offer n)=hit.
Proof. intros r b P I R A n hit. pose proof (eq_trans (lower_r_eqn s hphase) P) as Ph. pose proof (pending_verdict r Ph I) as Good.
 destruct (ready_pins r Good) as [V _]. assert (Clear:Bits.single r.[ReceiptSeen]=false) by exact (eq_trans (eq_sym V) I).
 assert (F:fired s io=true) by exact (proj2 (slot_fires_iff s io) (no_result_runs (offer r) b I)).
 assert (B:bus r (lower_sigma io)=b) by exact (pending_sample _ _ R I).
 assert (Clean:uninterrupted s io) by exact (sampled_clean r _ _ B R A). destruct Clean as [Reset NoAbort].
 destruct (ready_pins n (held_verdict s io P Reset NoAbort Good)) as [Valid Stable].
 assert (Latch:Bits.single n.[ReceiptSeen]=hit).
 { pose proof (eq_trans (eq_sym (seen_lower s)) Clear) as Empty.
   pose proof (late_edge_iff s io P I R A Empty) as Edge.
   refine (eq_trans (seen_lower (compiled_state s io)) (same_when_true _ hit _)). split.
   - intro New. destruct (proj1 Edge (make_edge s io Empty New)) as [_ Match]. exact (proj2 (receipt_match_pins r b) Match).
   - intro Match. exact (proj2 (proj2 Edge (conj F (proj1 (receipt_match_pins r b) Match)))). }
 exact (conj (eq_trans Valid Latch) (eq_trans Stable Latch)). Qed.
