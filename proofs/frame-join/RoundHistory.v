(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering.
Require Import FrameVerify SlotRetire ReceiptLifetime BeatWrite BeatHistory HashPair LeafStart MessageSchedule RoundCycle.
Local Notation regs := (ContextEnv.(env_t) R).
(* Newest tick first, as in run_ticks. Count only committed rule firings;
   a tick on which the rule did not fire cannot change the scheduled words. *)
Fixpoint firings (s:regs) (h:list responder) := match h with [] => 0 | io::t =>
 let k := firings s t in if fired (run_ticks s t) io then S k else k end.
Fixpoint clean_span (s:regs) (h:list responder) : Prop := match h with [] => True | io::t =>
 clean_span s t /\ (fired (run_ticks s t) io = true -> uninterrupted (run_ticks s t) io) end.
Fixpoint schedule_at (m:bits 512) k := match k with 0 => m | S n => permuted (schedule_at m n) end.
Fixpoint source_index i k := match k with 0 => i | S n => source_index (List.nth i sigma 0) n end.
Lemma sigma_bound i : i<16 -> List.nth i sigma 0 < 16.
Proof. do 16 (destruct i as [|i]; [cbv;lia|]); lia. Qed.
Lemma schedule_lane m k : forall i, i<16 -> lane (schedule_at m k) i = lane m (source_index i k).
Proof. induction k as [|k IH]; intros i I; [reflexivity|]. cbn [source_index schedule_at]. rewrite permutation_lane by assumption.
 apply IH,sigma_bound,I. Qed.
Theorem compiled_schedule_prefix (s:regs) h : phase s = Bits.of_nat 3 3 -> round_index s = 0%N ->
 clean_span s h -> firings s h <= 6 -> let last := run_ticks s h in
 quiet_span s h /\ phase last = phase s /\ message last = schedule_at (message s) (firings s h) /\ round_index last = N.of_nat (firings s h).
Proof. intros P R. induction h as [|io t IH]; [cbn [quiet_span clean_span run_ticks firings schedule_at]; auto|].
 intros [Span Clean]. cbn [firings]. set (a := run_ticks s t) in *. destruct (fired a io) eqn:F; intro Bound.
 - destruct (IH Span ltac:(lia)) as (Q & Ph & M & N). assert (B:(round_index a < 6)%N) by (rewrite N; lia).
   destruct (compiled_middle_round a io (eq_trans Ph P) B F (Clean eq_refl)) as (E & Ph' & M' & N').
   split; [exact (conj Q E)|]. split; [exact (eq_trans Ph' Ph)|]. split; [exact (eq_trans M' (f_equal permuted M))|].
   rewrite Nat2N.inj_succ. exact (eq_trans N' (f_equal N.succ N)).
 - destruct (IH Span Bound) as (Q & Ph & M & N).
   destruct (no_fire a io FrameHash.Phase F) as [Ph' E]. split; [exact (conj Q E)|]. split; [exact (eq_trans Ph' Ph)|].
   split; [exact (eq_trans (proj1 (no_fire a io FrameHash.Message F)) M)|].
   exact (eq_trans (f_equal (@Bits.to_N 3) (proj1 (no_fire a io FrameHash.RoundNo F))) N).
Qed.
Theorem leaf_final_round_words (s:regs) io w h : event s io = Data w -> phase s = Bits.of_nat 3 2 ->
 let start := compiled_state s io in clean_span start h -> firings start h = 6 -> let last := run_ticks start h in
 round_index last = 6%N /\ phase last = Bits.of_nat 3 3 /\ quiet_span start h /\
 forall i, i<16 -> lane (message last) i = lane (vect_app (saved_low s) w) (source_index i 6).
Proof. intros D P start C Six last. destruct (compiled_leaf_start _ _ _ D P) as (Ph & Msg & _ & Round & _).
 pose proof (f_equal (@Bits.to_N 3) Round) as Zero.
 destruct (compiled_schedule_prefix start h Ph Zero C ltac:(lia)) as (Q & Phase & M & Index).
 rewrite Six in M,Index. split; [exact Index|]. split; [exact (eq_trans Phase Ph)|]. split; [exact Q|].
 intros i I. refine (eq_trans (f_equal (fun v => lane v i) M) _).
 exact (eq_trans (schedule_lane _ 6 i I) (f_equal (fun v => lane v (source_index i 6)) Msg)).
Qed.
