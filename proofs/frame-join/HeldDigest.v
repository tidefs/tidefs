(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering PrimitiveProperties CompilerCorrectness.LoweringCorrectness.
Require Import FrameVerify ReadPort WriteProjection SlotPort SlotIdentity SlotCycle SlotRetire SlotStable ReceiptTree ReceiptWrite ReceiptLifetime BeatWrite EventCycle BeatHistory FlagHistory PlanPath HashBus HashLoadTree HashLoad HashPair LeafStart RoundCycle RoundHistory FoldTree ChunkSelect ChunkCycle.
Local Notation regs := (ContextEnv.(env_t) R).
Local Notation state := (ContextEnv.(env_t) (fun r => bits (width r))).
Local Notation run h p path s b := (@walk unit string reg port reg_equal (lower_R R) (lower_Sigma Sigma) ContextEnv s (Hash h) [1726] p (sample_ctx b) path None).
(* CV has no write below the phase-3 false edge. Phase has one more
   branch: the hash engine's take bit, tied low in the embedded engine. *)
Definition past_round := [false;false;false;false;false;false].
Definition held_checks (s:state) b k := let h:=hash_input s b in
 guard (valid 259 b) false (((guard (valid 259 h) false (guard (phase_is s 0) false
  (guard (phase_is s 1) false (guard (phase_is s 2) false (guard (phase_is s 3) false k)))) && true) && true) && true).
Local Opaque Bits.slice beq_dec vect_app Bits.plus.
Lemma held_cv s b : run FrameHash.CV cv_plan past_round s b = ([],held_checks s b true,None).
Proof. reflexivity. Qed.
Lemma held_phase s b : run FrameHash.Phase phase_plan (past_round ++ [true;false]) s b =
 ([],held_checks s b (guard (phase_is s 4) true (guard (valid 256 (hash_input s b)) false true)),None).
Proof. reflexivity. Qed.
Lemma take_tied_low w stop start accept : valid 256 (pack_hash w stop start accept) = false.
Proof. unfold valid,pack_hash. rewrite (@front_bits 259 1 _ _ 256 1),(@front_bits 258 1 _ _ 256 1),(@front_bits 257 1 _ _ 256 1),(@slice_concat_r 256 1) by lia. reflexivity. Qed.
Lemma hold_control (s:state) b : s.[hphase] = Bits.of_nat 3 4 -> valid 259 b = false -> addressed_abort s b = false ->
 held_checks s b true = true /\ held_checks s b (guard (phase_is s 4) true (guard (valid 256 (hash_input s b)) false true)) = true /\ classify s b = Quiet.
Proof. intros P Reset NoAbort.
 assert (Tests: phase_is s 0=false /\ phase_is s 1=false /\ phase_is s 2=false /\ phase_is s 3=false /\ phase_is s 4=true)
   by (unfold phase_is; rewrite P; repeat split; reflexivity).
 destruct Tests as (P0 & P1 & P2 & P3 & P4).
 assert (Idle:open_slot s=false) by (change (negb (stopped s) && phase_is s 0=false); now rewrite P0,Bool.andb_false_r).
 assert (Ready:beat_ready s=false) by (unfold beat_ready; now rewrite P1,P2,Bool.andb_false_r).
 destruct (hash_fields (Bits.slice 0 256 b) (stop_hash s b) (starting s b) (issued s b)) as [Stop _].
 change (valid 259 (hash_input s b)=stop_hash s b) in Stop. unfold stop_hash,starting,issued in Stop. rewrite NoAbort,Idle,Ready in Stop.
 assert (T:valid 256 (hash_input s b)=false) by apply take_tied_low.
 unfold held_checks,classify. now rewrite Reset,Stop,P0,P1,P2,P3,P4,T,NoAbort,Idle,Ready.
Qed.
Local Opaque low_advance fire classify projected cv_plan phase_plan.
Lemma held_tick (s:regs) io : phase s=Bits.of_nat 3 4 -> (fired s io=true -> uninterrupted s io) ->
 phase (compiled_state s io)=phase s /\ chain (compiled_state s io)=chain s /\ event s io=Quiet.
Proof. intros P Clean. destruct (fired s io) eqn:F.
 - destruct (Clean eq_refl) as [Reset NoAbort]. set (r:=lower_r s) in *. set (b:=bus r (lower_sigma io)) in *.
   destruct (hold_control r b (eq_trans (lower_r_eqn s hphase) P) Reset NoAbort) as (G & H & Q).
   split; [exact (commit_none s io F _ _ phase_tree (edge_write _ _ _ _ _ _ _ (held_phase r b) H))|].
   split; [exact (commit_none s io F _ _ cv_tree (edge_write _ _ _ _ _ _ _ (held_cv r b) G))|exact (eq_trans (fired_event_value s io F) Q)].
 - destruct (no_fire s io FrameHash.Phase F) as [Ph Q]. exact (conj Ph (conj (proj1 (no_fire s io FrameHash.CV F)) Q)).
Qed.
Theorem pending_digest s h : phase s=Bits.of_nat 3 4 -> clean_span s h ->
 let last:=run_ticks s h in phase last=phase s /\ chain last=chain s /\ cmd last=cmd s /\ quiet_span s h.
Proof. intro P. induction h as [|port h IH]; cbn [clean_span run_ticks quiet_span];[auto|].
 intros [Earlier Clean]. destruct (IH Earlier) as (Ph & CV & Word & Quiet).
 destruct (held_tick _ port (eq_trans Ph P) Clean) as (Ph' & CV' & Q).
 pose proof (held_cmd (run_ticks s h) port ltac:(rewrite Q;discriminate)) as Word'.
 exact (conj (eq_trans Ph' Ph) (conj (eq_trans CV' CV) (conj (eq_trans Word' Word) (conj Quiet Q)))).
Qed.
