(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering CompilerCorrectness.LoweringCorrectness.
Require Import FrameVerify SlotPort SlotIdentity SlotCycle SlotHold SlotRetire SlotStable ReceiptWrite ReceiptLifetime BeatWrite EventCycle BeatHistory HashLoadTree HashCycle HashPair LeafTree MessageSchedule RoundWrite.
Local Notation regs := (ContextEnv.(env_t) R).
Definition round_index (s:regs) := Bits.to_N s.[Hash FrameHash.RoundNo].
Definition fired (s:regs) (io:responder) := match fire (lower_r s) (lower_sigma io) with Some _ => true | None => false end.
Definition uninterrupted (s:regs) (io:responder) := let r := lower_r s in let b := bus r (lower_sigma io) in
 valid 259 b = false /\ addressed_abort r b = false.
Local Opaque low_advance fire classify projected msg_plan round_plan phase_plan permuted.
Lemma on_fire (s:regs) io h pl : hash_plan_of h _ _ low_advance = pl -> fired s io = true ->
 (compiled_state s io).[Hash h] = let r := lower_r s in
 match projected h r (bus r (lower_sigma io)) pl None with Some v => v | None => r.[Hash h] end.
Proof. intros Tree F. rewrite (compiled_load _ _ _ _ Tree). unfold fired in F. cbv zeta. destruct (fire _ _); [reflexivity|discriminate]. Qed.
Lemma no_fire (s:regs) io h : fired s io = false -> (compiled_state s io).[Hash h] = s.[Hash h] /\ event s io = Quiet.
Proof. intro F. unfold fired in F. destruct (fire _ _) eqn:E; [discriminate|]. split.
 - rewrite circuit_cycle. pose proof (failed_tick (lower_r s) (lower_sigma io) (fun r => lower_action (rules r)) E) as Hold.
   exact (eq_trans (f_equal (fun r => r.[Hash h]) Hold) (lower_r_eqn s (Hash h))).
 - unfold event,tick_event. now rewrite E. Qed.
Lemma fired_event_value (s:regs) io : fired s io = true -> event s io = classify (lower_r s) (bus (lower_r s) (lower_sigma io)).
Proof. unfold fired,event,tick_event. destruct (fire _ _); [reflexivity|discriminate]. Qed.
Theorem compiled_middle_round (s:regs) io : phase s = Bits.of_nat 3 3 -> (round_index s < 6)%N ->
 fired s io = true -> uninterrupted s io -> let next := compiled_state s io in
 event s io = Quiet /\ phase next = phase s /\ message next = permuted (message s) /\ round_index next = N.succ (round_index s).
Proof. intros P B F [Reset A] next. pose proof (eq_trans (lower_r_eqn s hphase) P) as H.
 pose proof (f_equal (@Bits.to_N 3) (lower_r_eqn s (Hash FrameHash.RoundNo))) as Idx.
 pose proof (eq_rect _ (fun n => (n<6)%N) B _ (eq_sym Idx)) as Bound.
 destruct (middle_selected (lower_r s) (bus (lower_r s) (lower_sigma io)) H Reset A Bound) as [OK Q].
 split; [exact (eq_trans (fired_event_value _ _ F) Q)|].
 split.
 - refine (eq_trans (on_fire _ _ _ _ phase_tree F) _).
   refine (eq_trans (f_equal (fun v => match v with Some w => w | None => (lower_r s).[hphase] end)
      (middle_write _ _ _ _ _ _ (schedule_phase _ _ None) OK)) _). exact (lower_r_eqn s hphase).
 - split.
   + refine (eq_trans (on_fire _ _ _ _ msg_tree F) _).
     refine (eq_trans (f_equal (fun v => match v with Some w => w | None => (lower_r s).[Hash FrameHash.Message] end)
       (middle_write _ _ _ _ _ _ (schedule_msg _ _ None) OK)) _). exact (f_equal permuted (lower_r_eqn s (Hash FrameHash.Message))).
   + refine (eq_trans (f_equal (@Bits.to_N 3) (on_fire _ _ _ _ round_tree F)) _).
     refine (eq_trans (f_equal (fun v => @Bits.to_N 3 (match v with Some w => w | None => (lower_r s).[Hash FrameHash.RoundNo] end))
       (middle_write _ _ _ _ _ _ (schedule_count _ _ None) OK)) _).
     exact (eq_trans (proj2 (round_bound _ Bound)) (f_equal N.succ Idx)).
Qed.
