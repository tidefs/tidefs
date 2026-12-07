(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering PrimitiveProperties.
Require Import FrameVerify ReadPort WriteProjection SlotPort SlotIdentity SlotCycle SlotStable ReceiptTree ReceiptWrite BeatWrite PlanPath HashBus HashLoadTree HashLoad FoldTree FoldIndex ChunkTree ParentTree BlockCarry.
Local Notation state := (ContextEnv.(env_t) (fun r => bits (width r))).
Local Notation run h p path s b := (@walk unit string reg port reg_equal (lower_R R) (lower_Sigma Sigma) ContextEnv s (Hash h) [1726] p (sample_ctx b) path None).
Definition phase_number (high:bool) := Bits.of_nat 3 (if high then 2 else 1).
Definition wait_path (high:bool) := if high then load_path else low_path.
Definition carry_checks (high:bool) := if high then load_guards else low_keep_checks.
Definition pause_checks (high:bool) (s:state) b := let h:=hash_input s b in
 let no_data := guard (valid 257 h) false true in
 let remaining := if high then guard (phase_is s 1) false (guard (phase_is s 2) true no_data)
                  else guard (phase_is s 1) true no_data in
 guard (valid 259 b) false (((guard (valid 259 h) false (guard (phase_is s 0) false remaining) && true) && true) && true).
Local Opaque Bits.slice beq_dec vect_app Bits.plus.
Lemma phase_pause high s b : run FrameHash.Phase phase_plan (wait_path high ++ [false]) s b = ([],pause_checks high s b,None).
Proof. destruct high;reflexivity. Qed.
Lemma subtree_low s b : run FrameHash.LeftTree subtree_plan low_path s b = ([],low_keep_checks s b,None).
Proof. reflexivity. Qed.
Lemma subtree_high s b : run FrameHash.LeftTree subtree_plan load_path s b = ([],load_guards s b,None).
Proof. reflexivity. Qed.
Lemma cv_high s b : run FrameHash.CV cv_plan load_path s b = ([],load_guards s b,None).
Proof. reflexivity. Qed.
(* No command, receipt, data or length payload is constrained. In particular,
   the caller need not preserve the data bits on a tick with valid clear. *)
Lemma pause_control high (s:state) b : s.[hphase]=phase_number high -> valid 259 b=false -> valid 257 b=false -> valid 1725 b=false ->
 carry_checks high s b=true /\ pause_checks high s b=true /\ classify s b=Quiet.
Proof. intros P Reset NoBeat NoAbort.
 assert (P0:phase_is s 0=false) by (unfold phase_is; rewrite P;destruct high;reflexivity).
 assert (Idle:open_slot s=false) by (change (negb (stopped s) && phase_is s 0=false); now rewrite P0,Bool.andb_false_r).
 assert (Abort:addressed_abort s b=false) by (unfold addressed_abort; now rewrite NoAbort,Bool.andb_false_r).
 assert (A:issued s b=false) by (unfold issued;now rewrite NoBeat,Bool.andb_false_r).
 destruct (hash_fields (Bits.slice 0 256 b) (stop_hash s b) (starting s b) (issued s b)) as (Stop & _ & Accept & _).
 change (valid 259 (hash_input s b)=stop_hash s b) in Stop. change (valid 257 (hash_input s b)=issued s b) in Accept.
 unfold stop_hash,starting in Stop. rewrite Abort,Idle,A in Stop. rewrite A in Accept.
 split;[|split];[destruct high;cbv [carry_checks load_guards low_keep_checks]|destruct high;unfold pause_checks|unfold classify];
 try (rewrite Reset,Abort,Idle,NoBeat,Bool.andb_false_r;reflexivity);
 rewrite Reset,Stop,P0; try rewrite Accept; unfold phase_is; rewrite P;reflexivity.
Qed.
