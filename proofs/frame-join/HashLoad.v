(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering PrimitiveProperties.
Require Import FrameVerify ReadPort WriteProjection SlotPort SlotIdentity SlotCycle SlotStable SlotVerdict ReceiptTree ReceiptWrite BeatWrite HashLoadTree HashBus PlanPath.
Local Notation state := (ContextEnv.(env_t) (fun r => bits (width r))).
Local Opaque Bits.slice beq_dec vect_app Bits.plus.
Lemma low_mux (s:state) b old : projected FrameHash.LowBeat s b low_plan old =
 let h := hash_input s b in if valid 259 b then old else if valid 259 h then old else
 if phase_is s 0 then old else if phase_is s 1 then
 (if valid 257 h then Some (Bits.slice 0 256 h) else old) else old.
Proof. reflexivity. Qed.
Lemma data_bus s b w : classify s b = Data w -> let h := hash_input s b in
 valid 259 b = false /\ valid 259 h = false /\ valid 257 h = true /\ Bits.slice 0 256 h = w.
Proof. intro C. destruct (on_data _ _ _ C) as (R & S & A & W).
 destruct (hash_fields (Bits.slice 0 256 b) (stop_hash s b) (starting s b) (issued s b)) as (Stop & _ & Accept & Word).
 exact (conj R (conj (eq_trans Stop S) (conj (eq_trans Accept A) (eq_trans Word (eq_sym W))))).
Qed.
Lemma phase_tests2 (s:state) : s.[hphase] = Bits.of_nat 3 2 ->
 phase_is s 0 = false /\ phase_is s 1 = false /\ phase_is s 2 = true.
Proof. unfold phase_is. intros ->. repeat split; vm_compute; reflexivity. Qed.
Lemma phase_tests1 (s:state) : s.[hphase] = Bits.of_nat 3 1 -> phase_is s 0 = false /\ phase_is s 1 = true.
Proof. unfold phase_is. intros ->. repeat split; vm_compute; reflexivity. Qed.
Definition guard (b t k:bool) := Bool.eqb b t && k.
Definition high_checks (s:state) b := let h := hash_input s b in
 guard (valid 259 b) false (((guard (valid 259 h) false (guard (phase_is s 0) false
  (guard (phase_is s 1) false (guard (phase_is s 2) true (guard (valid 257 h) true true)))) && true) && true) && true).
Lemma high_run (s:state) b old : @walk unit string reg port reg_equal (lower_R R) (lower_Sigma Sigma) ContextEnv s
 (Hash FrameHash.Message) [1726] msg_plan (sample_ctx b) [false;false;false;false;true;true] old =
 ([],high_checks s b,Some (vect_app s.[Hash FrameHash.LowBeat] (Bits.slice 0 256 (hash_input s b)))).
Proof. reflexivity. Qed.
Lemma high_message (s:state) b old w : classify s b = Data w -> s.[hphase] = Bits.of_nat 3 2 ->
 projected FrameHash.Message s b msg_plan old = Some (vect_app s.[Hash FrameHash.LowBeat] w).
Proof. intros D P. destruct (data_bus _ _ _ D) as (Reset & Stop & Accept & Word).
 destruct (phase_tests2 _ P) as (P0 & P1 & P2).
 apply (walk_sound (D:=reg_equal) s (Hash FrameHash.Message) msg_plan (sample_ctx b)
   [false;false;false;false;true;true] old []). rewrite high_run. unfold high_checks.
 now rewrite Reset,Stop,P0,P1,P2,Accept,Word.
Qed.
Definition low_checks (s:state) b := let h := hash_input s b in
 guard (valid 259 b) false (((guard (valid 259 h) false (guard (phase_is s 0) false
  (guard (phase_is s 1) true (guard (valid 257 h) true true))) && true) && true) && true).
Lemma low_phase (s:state) b old w : classify s b = Data w -> s.[hphase] = Bits.of_nat 3 1 ->
 projected FrameHash.Phase s b phase_plan old = Some (Bits.of_nat 3 2).
Proof. intros D P. destruct (data_bus _ _ _ D) as (R & Stop & A & _). destruct (phase_tests1 _ P) as (P0 & P1).
 apply (walk_sound (D:=reg_equal) s hphase phase_plan (sample_ctx b) [false;false;false;true;true] old []).
 transitivity ((@nil bool),low_checks s b,Some (Bits.of_nat 3 2)); [reflexivity|]. unfold low_checks. now rewrite R,Stop,P0,P1,A. Qed.
Lemma high_phase (s:state) b old w : classify s b = Data w -> s.[hphase] = Bits.of_nat 3 2 ->
 projected FrameHash.Phase s b phase_plan old = Some (Bits.of_nat 3 3).
Proof. intros D P. destruct (data_bus _ _ _ D) as (R & Stop & A & _). destruct (phase_tests2 _ P) as (P0 & P1 & P2).
 apply (walk_sound (D:=reg_equal) s hphase phase_plan (sample_ctx b) [false;false;false;false;true;true] old []).
 transitivity ((@nil bool),high_checks s b,Some (Bits.of_nat 3 3)); [reflexivity|]. unfold high_checks. now rewrite R,Stop,P0,P1,P2,A. Qed.
Lemma low_store (s:state) b old w : classify s b = Data w -> s.[hphase] = Bits.of_nat 3 1 ->
 projected FrameHash.LowBeat s b low_plan old = Some w.
Proof. intros D P. destruct (data_bus _ _ _ D) as (R & Stop & A & Word). destruct (phase_tests1 _ P) as (P0 & P1).
 rewrite low_mux. cbv zeta. now rewrite R,Stop,P0,P1,A,Word. Qed.
Lemma low_hold (s:state) b old : (forall w, classify s b <> Data w) ->
 projected FrameHash.LowBeat s b low_plan old = old.
Proof. intro No. rewrite low_mux. cbv zeta. unfold hash_input. destruct (hash_fields (Bits.slice 0 256 b) (stop_hash s b) (starting s b) (issued s b)) as (Stop & _ & A & _).
 rewrite Stop,A. destruct (valid 259 b) eqn:R, (stop_hash s b) eqn:S, (phase_is s 0) eqn:P0,
 (phase_is s 1), (issued s b) eqn:V; try reflexivity.
 exfalso. unfold stop_hash in S. rewrite Bool.orb_false_iff in S. destruct S as [N Good].
 rewrite Bool.orb_false_iff in N. destruct N as [Abort _]. rewrite V in Good. change (wrong_beat s b = false) in Good.
 assert (NotIdle:open_slot s = false).
 { unfold open_slot. change (negb (stopped s) && phase_is s 0 = false). now rewrite P0,Bool.andb_false_r. }
 apply (No (Bits.slice 0 256 b)). unfold classify. fold (issued s b). rewrite R,Abort,NotIdle,V,Good. reflexivity.
Qed.
