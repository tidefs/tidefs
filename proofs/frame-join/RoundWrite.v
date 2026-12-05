(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering PrimitiveProperties.
Require Import FrameVerify ReadPort WriteProjection SlotPort SlotIdentity SlotCycle SlotStable SlotVerdict ReceiptTree ReceiptWrite BeatWrite PlanPath HashBus HashLoadTree HashLoad LeafTree MessageSchedule.
Local Notation state := (ContextEnv.(env_t) (fun r => bits (width r))).
Local Opaque Bits.slice beq_dec vect_app Bits.plus.
Definition middle_path := [false;false;false;false;false;true;false].
Definition last_round (s:state) := eq_word s.[Hash FrameHash.RoundNo] (Bits.of_nat 3 6).
Definition middle_checks (s:state) b := let h := hash_input s b in
 guard (valid 259 b) false (((guard (valid 259 h) false (guard (phase_is s 0) false
  (guard (phase_is s 1) false (guard (phase_is s 2) false (guard (phase_is s 3) true
  (guard (last_round s) false true))))) && true) && true) && true).
Definition increment (v:bits 3) := Bits.plus v (Bits.of_nat 3 1).
Local Notation path_run h p s b old := (@walk unit string reg port reg_equal (lower_R R) (lower_Sigma Sigma) ContextEnv s (Hash h) [1726] p (sample_ctx b) middle_path old).
Lemma schedule_msg s b old : path_run FrameHash.Message msg_plan s b old =
 ([],middle_checks s b,Some (permuted s.[Hash FrameHash.Message])).
Proof. reflexivity. Qed.
Lemma schedule_count s b old : path_run FrameHash.RoundNo round_plan s b old =
 ([],middle_checks s b,Some (increment s.[Hash FrameHash.RoundNo])).
Proof. reflexivity. Qed.
Lemma schedule_phase s b old : path_run FrameHash.Phase phase_plan s b old = ([],middle_checks s b,old).
Proof. reflexivity. Qed.
Lemma round_bound (v:bits 3) : (Bits.to_N v < 6)%N -> eq_word v (Bits.of_nat 3 6) = false /\ Bits.to_N (increment v) = N.succ (Bits.to_N v).
Proof. destruct v as [a [b [c []]]]. destruct a,b,c; vm_compute; intuition discriminate. Qed.
Lemma phase3_tests (s:state) : s.[hphase] = Bits.of_nat 3 3 ->
 phase_is s 0 = false /\ phase_is s 1 = false /\ phase_is s 2 = false /\ phase_is s 3 = true.
Proof. unfold phase_is. intros ->. repeat split; vm_compute; reflexivity. Qed.
Lemma phase3_input (s:state) : s.[hphase] = Bits.of_nat 3 3 -> open_slot s = false /\ beat_ready s = false.
Proof. intro P. destruct (phase3_tests _ P) as (P0 & P1 & P2 & _). split.
 - change (negb (stopped s) && phase_is s 0 = false). now rewrite P0,Bool.andb_false_r.
 - unfold beat_ready. now rewrite P1,P2,Bool.andb_false_r. Qed.
Lemma middle_selected (s:state) b : s.[hphase] = Bits.of_nat 3 3 -> valid 259 b = false -> addressed_abort s b = false ->
 (Bits.to_N s.[Hash FrameHash.RoundNo] < 6)%N -> middle_checks s b = true /\ classify s b = Quiet.
Proof. intros P Reset NoAbort Bound. destruct (phase3_tests _ P) as (P0 & P1 & P2 & P3). destruct (phase3_input _ P) as [Idle Ready].
 destruct (round_bound _ Bound) as [Last _].
 assert (Stop:valid 259 (hash_input s b) = false).
 { destruct (hash_fields (Bits.slice 0 256 b) (stop_hash s b) (starting s b) (issued s b)) as [S _].
   refine (eq_trans S _). unfold stop_hash,starting,issued. now rewrite NoAbort,Idle,Ready. }
 change (last_round s = false) in Last.
 split; [unfold middle_checks; now rewrite Reset,Stop,P0,P1,P2,P3,Last|unfold classify; now rewrite Reset,NoAbort,Idle,Ready]. Qed.
Lemma middle_write h p s b old v : path_run h p s b old = ([],middle_checks s b,v) -> middle_checks s b = true -> projected h s b p old = v.
Proof. intros Run Ok. apply (walk_sound (D:=reg_equal) s (Hash h) p (sample_ctx b) middle_path old []).
 exact (eq_trans Run (f_equal (fun k => ((@nil bool),k,v)) Ok)). Qed.
