(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering PrimitiveProperties.
Require Import FrameVerify SlotPort SlotIdentity SlotStable ReceiptWrite BeatWrite HashBus HashLoad RoundWrite FoldWrite.
Local Notation state := (ContextEnv.(env_t) (fun r => bits (width r))).
Definition edge_path := [false;false;false;false;false;true;true;false;false;false].
Definition pair_path odd := edge_path ++ [odd].
Definition edge_guards (s:state) b k := let h := hash_input s b in
 guard (valid 259 b) false (((guard (valid 259 h) false (guard (phase_is s 0) false
  (guard (phase_is s 1) false (guard (phase_is s 2) false (guard (phase_is s 3) true
  (guard (last_round s) true (guard (eq_word s.[Hash FrameHash.Node] (Bits.of_nat 2 2)) false
   (guard (eq_word s.[Hash FrameHash.Node] (Bits.of_nat 2 1)) false
    (guard (mismatch s.[Hash FrameHash.BlockNo] (Bits.of_nat 4 15)) false k)))))))) && true) && true) && true).
Definition chunk_odd (s:state) := valid 0 s.[Hash FrameHash.Chunk].
Definition pair_guards s b odd := edge_guards s b (guard (chunk_odd s) odd true).
Lemma edge_control (s:state) b : s.[hphase] = Bits.of_nat 3 3 -> valid 259 b = false -> addressed_abort s b = false ->
 Bits.to_N s.[Hash FrameHash.RoundNo] = 6%N -> s.[Hash FrameHash.Node] = Bits.zeroes 2 -> Bits.to_N s.[Hash FrameHash.BlockNo] = 15%N ->
 edge_guards s b true = true /\ (forall odd, chunk_odd s = odd -> pair_guards s b odd = true) /\ classify s b = Quiet.
Proof. intros P Reset NoAbort Six Node B. destruct (phase3_tests _ P) as (P0 & P1 & P2 & P3). destruct (phase3_input _ P) as [Idle Ready].
 assert (Stop:valid 259 (hash_input s b) = false).
 { destruct (hash_fields (Bits.slice 0 256 b) (stop_hash s b) (starting s b) (issued s b)) as [S _].
   refine (eq_trans S _). unfold stop_hash,starting,issued. now rewrite NoAbort,Idle,Ready. }
 pose proof (round_six _ Six) as Last. change (last_round s = true) in Last.
 assert (End:forall v:bits 4, Bits.to_N v = 15%N -> mismatch v (Bits.of_nat 4 15) = false).
 { intros [a [c [d [e []]]]]. destruct a,c,d,e; vm_compute; intuition discriminate. }
 assert (G:edge_guards s b true = true).
 { unfold edge_guards. rewrite Reset,Stop,P0,P1,P2,P3,Last,Node.
   match goal with |- context[guard ?test false true] => assert (E:test=false) by exact (End _ B); rewrite E end. vm_compute; reflexivity. }
 split;[exact G|]. split;[intros odd Eq; unfold pair_guards; rewrite Eq; destruct odd; exact G|].
 unfold classify. now rewrite Reset,NoAbort,Idle,Ready. Qed.
