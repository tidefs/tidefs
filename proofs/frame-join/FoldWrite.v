(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering PrimitiveProperties.
Require Import FrameVerify ReadPort WriteProjection SlotPort SlotIdentity SlotCycle SlotStable ReceiptTree ReceiptWrite BeatWrite PlanPath HashBus HashLoadTree HashLoad LeafTree RoundWrite MixPath MixSite FoldValue FoldTree FoldPath.
Local Notation state := (ContextEnv.(env_t) (fun r => bits (width r))).
Local Notation dst := (Hash FrameHash.CV).
Local Opaque Bits.slice beq_dec vect_app Bits.plus Bits.xor.
Definition next_block (x:bits 4) := Bits.plus x (Bits.of_nat 4 1).
Lemma ordinary_block (x:bits 4) : (Bits.to_N x < 15)%N -> mismatch x (Bits.of_nat 4 15) = true /\ Bits.to_N (next_block x) = N.succ (Bits.to_N x).
Proof. destruct x as [a [b [c [d []]]]]. destruct a,b,c,d; vm_compute; intuition discriminate. Qed.
Lemma round_six (x:bits 3) : Bits.to_N x = 6%N -> eq_word x (Bits.of_nat 3 6) = true.
Proof. destruct x as [a [b [c []]]]. destruct a,b,c; vm_compute; intuition discriminate. Qed.
Lemma body_control (s:state) b : s.[hphase] = Bits.of_nat 3 3 -> valid 259 b = false -> addressed_abort s b = false ->
 Bits.to_N s.[Hash FrameHash.RoundNo] = 6%N -> s.[Hash FrameHash.Node] = Bits.zeroes 2 -> (Bits.to_N s.[Hash FrameHash.BlockNo] < 15)%N ->
 body_guards s b = true /\ classify s b = Quiet.
Proof. intros P Reset NoAbort Six Node B. destruct (phase3_tests _ P) as (P0 & P1 & P2 & P3). destruct (phase3_input _ P) as [Idle Ready].
 assert (Stop:valid 259 (hash_input s b) = false).
 { destruct (hash_fields (Bits.slice 0 256 b) (stop_hash s b) (starting s b) (issued s b)) as [S _].
   refine (eq_trans S _). unfold stop_hash,starting,issued. now rewrite NoAbort,Idle,Ready. }
 pose proof (round_six _ Six) as Last. change (last_round s = true) in Last.
 destruct (ordinary_block _ B) as [NotEnd _]. split.
 - unfold body_guards. rewrite Reset,Stop,P0,P1,P2,P3,Last,Node.
   match goal with |- context[guard ?end_test true true] =>
    assert (E:end_test = true) by exact NotEnd; rewrite E end. vm_compute; reflexivity.
 - unfold classify. now rewrite Reset,NoAbort,Idle,Ready. Qed.
Local Notation run h p path s b old := (@walk unit string reg port reg_equal (lower_R R) (lower_Sigma Sigma) ContextEnv s (Hash h) [1726] p (sample_ctx b) path old).
Lemma body_block_run s b old : run FrameHash.BlockNo block_plan body_path s b old = ([],body_guards s b,Some (next_block s.[Hash FrameHash.BlockNo])).
Proof. reflexivity. Qed.
Lemma body_phase_run s b old : run FrameHash.Phase phase_plan body_path s b old = ([],body_guards s b,Some (Bits.of_nat 3 1)).
Proof. reflexivity. Qed.
Lemma body_write h p s b old v : run h p body_path s b old = ([],body_guards s b,v) -> body_guards s b = true -> projected h s b p old = v.
Proof. intros Run Ok. apply (walk_sound (D:=reg_equal) s (Hash h) p (sample_ctx b) body_path old []).
 exact (eq_trans Run (f_equal (fun k => ((@nil bool),k,v)) Ok)). Qed.
Local Opaque walk follow cv_plan cv_term seventh.
Lemma cv_selected (s:state) b : body_guards s b = true -> projected FrameHash.CV s b cv_plan None = Some (seventh s.[Hash FrameHash.MixState] s.[Hash FrameHash.Message]).
Proof. intro OK. pose proof (follow_sound dst s b None cv_plan Sample body_path None) as V.
 rewrite body_source in V. pose proof (body_tests s b None) as G. rewrite OK in G.
 apply (walk_sound (D:=reg_equal) s dst cv_plan (sample_ctx b) body_path None []).
 change (let '(r,_,v) := walk (D:=reg_equal) s dst cv_plan (sample_ctx b) body_path None in r=[] /\ v=value dst s b None (Some cv_term)) in V.
 destruct (walk (D:=reg_equal) s dst cv_plan (sample_ctx b) body_path None) as [[q k] w]. cbn [fst] in G. injection G as -> ->.
 destruct V as [_ ->]. now rewrite fold_value. Qed.
