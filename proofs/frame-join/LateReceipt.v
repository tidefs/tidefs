(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering CompilerCorrectness.LoweringCorrectness.
Require Import FrameVerify SlotPort SlotIdentity SlotCycle SlotHold SlotRetire SlotStable SlotVerdict ReceiptWrite ReceiptCycle ReceiptOrigin ReceiptLifetime HashPair RoundCycle.
Local Notation regs := (ContextEnv.(env_t) R).
Local Notation state := (ContextEnv.(env_t) (fun r => bits (width r))).
(* The port is not yet valid. Premature take/start/data need no assumptions;
   none can retire a pending result, change the command or spoil the hash. *)
Lemma late_value (s:state) b : s.[hphase]=Bits.of_nat 3 4 -> valid 387 (offer s)=false ->
 valid 259 b=false -> addressed_abort s b=false -> Bits.single s.[ReceiptSeen]=false ->
 receipt_value s b = receipt_matches s b.
Proof. intros P Invalid Reset NoAbort Clear.
 assert (Idle:open_slot s=false) by (unfold open_slot; rewrite P; change (negb (stopped s) && false = false); apply Bool.andb_false_r).
 assert (Ready:beat_ready s=false) by (unfold beat_ready,phase_is; rewrite P; change (negb (stopped s) && false=false); apply Bool.andb_false_r).
 rewrite port_held_bit,status_select,Idle,busy_layout,layout_held in Invalid.
 unfold receipt_value,receipt_listens,pending. now rewrite Reset,Idle,Invalid,Clear,Ready,NoAbort.
Qed.
Lemma pending_sample (w:bits 455) (b:bits 1726) : valid 259 b=false -> valid 387 w=false -> sample_word w b=b.
Proof. unfold sample_word. now intros -> ->. Qed.
Local Opaque offer receipt_value fire.
Theorem late_edge_iff (s:regs) io : let r:=lower_r s in let b:=incoming s io in
 phase s=Bits.of_nat 3 4 -> valid 387 (offer r)=false -> valid 259 b=false ->
 addressed_abort r b=false -> seen s=false ->
 (edge s io <-> fired s io=true /\ valid 1212 b=true /\ valid 816 r.[Command]=true /\
                 Bits.slice 1213 512 b=command_record r).
Proof. intros r b P Invalid Reset NoAbort Clear.
 pose proof (eq_trans (seen_lower s) Clear) as Empty. change (Bits.single r.[ReceiptSeen]=false) in Empty.
 assert (Value:receipt_value r b = receipt_matches r b) by
   exact (late_value r b (eq_trans (lower_r_eqn s hphase) P) Invalid Reset NoAbort Empty).
 assert (Sample:sample_word (offer r) b = b) by exact (pending_sample _ _ Reset Invalid).
 set (matches:=valid 1212 b=true /\ valid 816 r.[Command]=true /\ Bits.slice 1213 512 b=command_record r).
 fold matches. unfold edge. fold r. rewrite Empty,compiled_receipt. unfold latch_after,fired. fold r. fold b.
 change ((false=false /\ Bits.single (match fire r (lower_sigma io) with
   | Some _ => Ob~(receipt_value r (sample_word (offer r) b)) | None => r.[ReceiptSeen] end)=true) <-> (match fire r (lower_sigma io) with Some _ => true | None => false end)=true /\ matches).
 rewrite Sample,Value. destruct (fire r (lower_sigma io)); [|rewrite Empty; intuition discriminate].
 change (false=false /\ receipt_matches r b=true <-> true=true /\ matches).
 unfold matches,receipt_matches. rewrite !Bool.andb_true_iff,eq_word_iff. tauto.
Qed.
