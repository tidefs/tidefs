(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering PrimitiveProperties CompilerCorrectness.LoweringCorrectness.
Require Import FrameVerify SlotPort SlotIdentity SlotCycle SlotHold SlotRetire SlotStable SlotVerdict ReceiptWrite ReceiptCycle ReceiptLifetime ReceiptOrigin BeatWrite EventCycle BeatCount.
Local Notation regs := (ContextEnv.(env_t) R).
Local Notation state := (ContextEnv.(env_t) (fun r => bits (width r))).
Definition event (s:regs) (io:responder) := tick_event (lower_r s) (lower_sigma io).
Definition count (s:regs) := Bits.to_N s.[Beats].
(* The high bit of the eight-bit counter is the explicit frame-size bound. *)
Lemma index_small (x:bits 8) : valid 7 x = false -> (Bits.to_N x < 128)%N.
Proof.
 destruct x as [b0 [b1 [b2 [b3 [b4 [b5 [b6 [b7 []]]]]]]]].
 destruct b7; [discriminate|]. intros _. destruct b6,b5,b4,b3,b2,b1,b0; reflexivity.
Qed.
Lemma qualified_beat (s:state) b : wrong_beat s b = false ->
 (Bits.to_N s.[Beats] < 128)%N /\ Bits.slice 261 6 b = Bits.of_nat 6 32 /\
 (valid 260 b = true <-> Bits.to_N s.[Beats] = 127%N).
Proof. unfold wrong_beat,mismatch. rewrite !Bool.orb_false_iff,!Bool.negb_false_iff,!eq_word_iff.
 intros [[High Length] Last]. split; [now apply index_small|]. split; [exact Length|].
 unfold valid. rewrite Last. change (eq_word s.[Beats] (Bits.of_nat 8 127) = true <-> Bits.to_N s.[Beats] = 127%N).
 rewrite eq_word_iff,numeric_eq. reflexivity. Qed.
Lemma selected s b w : classify s b = Data w -> valid 259 b = false /\ beat_ready s = true /\
 valid 257 b = true /\ addressed_abort s b = false /\ wrong_beat s b = false /\ w = Bits.slice 0 256 b.
Proof. unfold classify. destruct (valid 259 b), (addressed_abort s b), (open_slot s && valid 258 b); try discriminate.
 destruct ((beat_ready s && valid 257 b) && negb (wrong_beat s b)) eqn:E; try discriminate.
 rewrite !Bool.andb_true_iff,Bool.negb_true_iff in E. intros [= <-]. tauto. Qed.
Lemma data_reply s offered b w : classify s (sample_word offered b) = Data w -> classify s b = Data w.
Proof. unfold sample_word. destruct (valid 259 b || valid 387 offered); [|auto].
 change (Quiet = Data w -> classify s b = Data w). discriminate. Qed.
Lemma ctl_second {n} off (v:bits n) : off+4 <= n -> valid (off+1) v = valid 1 (Bits.slice off 4 v).
Proof. intro H. unfold valid. rewrite !first_wire,!slice_list by lia.
 rewrite skipn_firstn,skipn_skipn. replace (1+off) with (off+1) by lia.
 now destruct (skipn (off+1) (vect_to_list v)). Qed.
Lemma layout_ready d c h r i b f : valid 260 (status_layout d c h r i b f) = r.
Proof. unfold valid,status_layout. rewrite (@front_bits 263 1 _ _ 260 1), (@front_bits 262 1 _ _ 260 1),
 (@front_bits 261 1 _ _ 260 1) by lia. rewrite (@slice_concat_r 260 1). reflexivity. Qed.
Lemma ready_pin (s:state) : valid 388 (offer s) = beat_ready s.
Proof. pose proof (pack_slices (Bits.slice 0 259 (status s)) (offered_tag s)
 (Bits.slice 259 4 (status s)) (offered_ticket s)) as P. cbv zeta in P. rewrite <- offered_word in P.
 destruct P as (_ & C & _). transitivity (valid 260 (status s)).
 - exact (eq_trans (@ctl_second 455 387 (offer s) ltac:(lia))
    (eq_trans (f_equal (@valid 4 1) C) (eq_sym (@ctl_second 264 259 (status s) ltac:(lia))))).
 - rewrite status_select. destruct (open_slot s) eqn:O.
   + unfold open_slot in O. apply Bool.andb_true_iff in O as [_ Phase]. apply beq_dec_iff in Phase.
     unfold beat_ready,phase_is. rewrite Phase. destruct (negb (stopped s)); reflexivity.
   + rewrite busy_layout. apply layout_ready.
Qed.
Local Opaque fire classify bus offer.
Lemma data_pins (s:regs) io w : event s io = Data w -> let r := lower_r s in let b := incoming s io in
 (Bits.to_N r.[Beats] < 128)%N /\ valid 388 (offer r) = true /\ valid 257 b = true /\
 Bits.slice 261 6 b = Bits.of_nat 6 32 /\ (valid 260 b = true <-> Bits.to_N r.[Beats] = 127%N) /\ w = Bits.slice 0 256 b.
Proof. unfold event,tick_event. destruct (fire _ _); try discriminate.
 intro E. pose proof (data_reply (lower_r s) (offer (lower_r s)) (incoming s io) w E) as Raw.
 destruct (selected _ _ _ Raw) as (_ & Ready & V & _ & Good & W).
 destruct (qualified_beat _ _ Good) as (Bound & Length & Last). exact (conj Bound (conj (eq_trans (ready_pin _) Ready) (conj V (conj Length (conj Last W))))).
Qed.
Local Transparent classify.
Lemma start_is_load (s:state) b : classify s b = StartFrame <-> load s b = true.
Proof. unfold classify,load. fold (@valid 1726 258 b) (@valid 1726 259 b).
 destruct (valid 259 b); [rewrite Bool.andb_false_r; intuition discriminate|]. rewrite Bool.andb_true_r.
 destruct (open_slot s) eqn:O.
 - assert (A:addressed_abort s b = false) by (unfold addressed_abort,pending; rewrite O; reflexivity).
   rewrite A. destruct (valid 258 b); cbn [andb]; [tauto|]. destruct ((beat_ready s && valid 257 b) && negb (wrong_beat s b)); intuition discriminate.
 - destruct (addressed_abort s b), ((beat_ready s && valid 257 b) && negb (wrong_beat s b)); cbn [andb]; intuition discriminate.
Qed.
Lemma event_capture s io : event s io = StartFrame <-> capture_tick s io = true.
Proof. unfold event,tick_event,capture_tick,did_capture. destruct (fire _ _); [apply start_is_load|intuition discriminate]. Qed.
Definition observe (old:list (bits 256)) e := match e with Quiet => old | StartFrame => [] | Data w => w::old end.
(* Newest word first. A committed capture discards the old sequence, even
   when the new command is bit-identical. Fold the real compiled tick trace. *)
Fixpoint frame_words (s:regs) (h:list responder) := match h with
 | [] => [] | io::t => observe (frame_words s t) (event (run_ticks s t) io) end.
Lemma below_wrap (n:N) : (n < 128 -> n+1 < 256)%N. Proof. lia. Qed.
Lemma count_next (s:regs) io : count (compiled_state s io) = match event s io with
 | Quiet => count s | StartFrame => 0%N | Data _ => (count s + 1)%N end.
Proof.
 pose proof (compiled_count s io) as C.
 change ((compiled_state s io).[Beats] = match counter_write (lower_r s) (event s io) None with
   Some v => v | None => (lower_r s).[Beats] end) in C.
 refine (eq_trans (f_equal (@Bits.to_N 8) C) _).
 destruct (event s io) as [| |w] eqn:E; cbn [counter_write].
 - exact (f_equal (@Bits.to_N 8) (lower_r_eqn s Beats)).
 - reflexivity.
 - destruct (data_pins _ _ _ E) as (Bound & _). rewrite Bits.to_N_plus.
   change (((Bits.to_N (lower_r s).[Beats] + 1) mod 256)%N = (Bits.to_N s.[Beats] + 1)%N).
   rewrite N.mod_small by exact (below_wrap _ Bound). exact (f_equal (fun v:bits 8 => (Bits.to_N v + 1)%N) (lower_r_eqn s Beats)).
Qed.
Theorem frame_count_history s h : count s = 0%N -> count (run_ticks s h) = N.of_nat (List.length (frame_words s h)).
Proof. intro Zero. induction h as [|io t IH]; [exact Zero|]. cbn [run_ticks frame_words]. rewrite count_next.
 destruct (event _ _); cbn [observe List.length]; try assumption; [reflexivity|]. rewrite Nat2N.inj_succ; lia. Qed.
Theorem stable_frame_count (s:regs) h : count s = 0%N -> valid 390 (offer (lower_r (run_ticks s h))) = true ->
 List.length (frame_words s h) = 128.
Proof. intros Start Stable. destruct (proj1 (port_stable_iff _) Stable) as (_ & _ & _ & _ & Len & _).
 pose proof (f_equal (@Bits.to_N 8) (lower_r_eqn (run_ticks s h) Beats)) as L.
 change (Bits.to_N (lower_r (run_ticks s h)).[Beats] = count (run_ticks s h)) in L.
 apply Nat2N.inj. exact (eq_trans (eq_sym (frame_count_history s h Start)) (eq_trans (eq_sym L) Len)).
Qed.

(* No power-up assumption is needed if the trace begins with a committed
   command capture. Later captures restart frame_words, not just the count. *)
Corollary stable_after_capture (s:regs) io h : capture_tick s io = true ->
 let fresh := compiled_state s io in valid 390 (offer (lower_r (run_ticks fresh h))) = true ->
 List.length (frame_words fresh h) = 128.
Proof. intros Cap fresh. apply stable_frame_count. unfold fresh. rewrite count_next.
 rewrite (proj2 (event_capture _ _) Cap). reflexivity. Qed.
