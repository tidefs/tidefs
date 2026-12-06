(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering CompilerCorrectness.LoweringCorrectness.
Require Import FrameVerify SlotPort SlotIdentity SlotHold SlotRetire SlotStable SlotVerdict ReceiptWrite ReceiptOrigin ReceiptLifetime BeatWrite EventCycle BeatHistory HashPair LeafStart RoundCycle ChunkStream FrameBegin FrameDigest FrameWordsDigest CapturedDigest RoundHistory HeldDigest.
Local Opaque offer digest_words frame_ticks.
Local Notation regs := (ContextEnv.(env_t) R).
Definition pins (s:regs) := offer (lower_r s).
Definition waits (word:bits 455) (io:responder) :=
 let reply := lower_sigma io VerifyIO word in valid 256 reply = false /\ valid 259 reply = false.
Definition takes (word:bits 455) (io:responder) :=
 let reply := lower_sigma io VerifyIO word in valid 256 reply = true /\ valid 259 reply = false.

Lemma blocked_bits v t r : v=true -> t=false -> r=false -> v && negb (t || r) = true.
Proof. now intros -> -> ->. Qed.
Lemma taken_bits v t r : v=true -> t=true -> r=false -> r || (v && t) = true.
Proof. now intros -> -> ->. Qed.

(* The consumer may change every other reply bit on every waiting tick.
   Use the same callback argument in the hypothesis as on the actual port. *)
Lemma hold_result (s:regs) h : valid 387 (pins s) = true ->
 Forall (waits (pins s)) h -> run_ticks s h = s.
Proof.
 intros Valid Wait. induction Wait as [|port h [Take Reset] _ IH]; [reflexivity|].
 cbn [run_ticks]. rewrite IH.
 assert (Stall:backpressure (pins s) (lower_sigma port VerifyIO (pins s)) = true).
 { exact (blocked_bits _ _ _ Valid Take Reset). }
 apply (equiv_eq ContextEnv). intro r. unfold compiled_state. rewrite getenv_create.
 exact (compiled_stall s port Stall r).
Qed.
Lemma retire_result (s:regs) io : valid 387 (pins s) = true -> takes (pins s) io ->
 let next := compiled_state s io in pins next = idle_offer /\ seen next = false.
Proof.
 intros Valid [Take Reset] next. assert (Rel:release_requested (pins s) (incoming s io) = true).
 { unfold release_requested. change (valid 259 (lower_sigma io VerifyIO (pins s)) ||
    (valid 387 (pins s) && valid 256 (lower_sigma io VerifyIO (pins s))) = true).
   exact (taken_bits _ _ _ Valid Take Reset). }
 destruct (compiled_retirement s io Rel) as [Idle Clear]. split; [exact Idle|exact (f_equal Bits.single Clear)].
Qed.

(* The digest/status and transaction identity are observed on the particular
   word the consumer takes, not sampled from registers after retirement. *)
Theorem captured_frame_transfer (s:regs) io a b c d left right root gap waits_ take :
 event s io = StartFrame -> valid_command s io ->
 let fresh := compiled_state s io in supplied fresh a b ->
 let p := pair_end fresh a b in completes p left ->
 let mid := compressed p left in supplied mid c d ->
 let q := pair_end mid c d in completes q right -> let r := compressed q right in completes r root ->
 let hist := frame_ticks a b c d left right root in let rooted := run_ticks fresh hist in
 clean_span rooted gap -> let held := run_ticks rooted gap in
 valid 390 (pins held) = true -> Forall (waits (pins held)) waits_ ->
 let at_take := run_ticks held waits_ in let word := pins at_take in takes word take ->
 let ws := rev (frame_words fresh (gap ++ hist)) in let next := compiled_state at_take take in
 valid 387 word = true /\ valid 390 word = true /\ List.length ws = 128 /\
 (exists digest, digest_words ws = Some digest /\ Bits.slice 0 259 word = vect_app digest (Bits.zeroes 3)) /\
 Bits.slice 259 128 word = Bits.slice 688 128 (cmd rooted) /\
 Bits.slice 391 64 word = Bits.slice 817 64 (cmd rooted) /\
 (exists late rx early, gap ++ hist = late ++ rx::early /\ edge (run_ticks fresh early) rx /\
   unbroken (run_ticks fresh early) (late ++ [rx]) /\
   valid 1212 (incoming (run_ticks fresh early) rx) = true /\
   Bits.slice 1213 512 (incoming (run_ticks fresh early) rx) = command_record (lower_r held)) /\
 pins next = idle_offer /\ seen next = false.
Proof.
 intros Start Good fresh AB p L mid CD q R r Z hist rooted Clean held Stable Wait at_take word Take ws next.
 destruct (captured_frame_digest s io a b c d left right root Start Good AB L CD R Z) as (Len & Phase & Digest).
 fold hist in Len,Phase,Digest. rewrite words_after_capture in Len,Digest by exact Start.
 rewrite run_append in Phase,Digest. change (phase rooted=Bits.of_nat 3 4) in Phase.
 destruct (pending_digest rooted gap Phase Clean) as (_ & CVheld & Same & Quiet).
 assert (Words:frame_words fresh (gap ++ hist)=frame_words fresh hist) by exact (quiet_append fresh gap hist Quiet).
 assert (D:digest_words ws = Some (chain held)).
 { unfold ws. rewrite Words. exact (eq_trans Digest (f_equal (@Some (bits 256)) (eq_sym CVheld))). }
 assert (N:List.length ws=128) by (unfold ws;rewrite Words;exact Len).
 destruct (stable_payload (lower_r held) Stable) as (Valid & Payload & Tag & Ticket).
 pose proof (proj1 (port_stable_iff (lower_r held)) Stable) as (_ & _ & _ & _ & _ & _ & _ & _ & _ & CV & _).
 assert (H:at_take=held) by (apply hold_result; assumption).
 assert (W:word=pins held) by exact (f_equal pins H).
 assert (V:valid 387 word=true) by (rewrite W;exact Valid).
 destruct (retire_result at_take take V Take) as [Idle Clear].
 split;[exact V|]. rewrite W. split;[exact Stable|]. split;[exact N|]. split.
 - exists (chain held). split; [exact D|].
   exact (eq_trans Payload (f_equal (fun d => vect_app d (Bits.zeroes 3))
     (eq_trans (eq_sym CV) (lower_r_eqn held (Hash FrameHash.CV))))).
 - split;[exact (eq_trans Tag (f_equal (@Bits.slice 945 688 128) (eq_trans (lower_r_eqn held Command) Same)))|].
   split;[exact (eq_trans Ticket (f_equal (@Bits.slice 945 817 64) (eq_trans (lower_r_eqn held Command) Same)))|].
   split; [|exact (conj Idle Clear)].
   pose proof (compiled_capture_clears s io (proj1 (event_capture s io) Start)) as Empty.
   pose proof (run_append fresh gap hist) as AtHeld. change (run_ticks fresh (gap ++ hist)=held) in AtHeld.
   assert (Offered:valid 390 (pins (run_ticks fresh (gap ++ hist)))=true) by (rewrite AtHeld;exact Stable).
   destruct (stable_receipt_history fresh (gap ++ hist) Empty Offered) as (late & rx & early & Split & Edge & Window & _ & Rx & Wire).
   rewrite AtHeld in Wire.
   exists late,rx,early. exact (conj Split (conj Edge (conj Window (conj Rx Wire)))).
Qed.
