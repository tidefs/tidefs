(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering PrimitiveProperties.
Require Import FrameVerify SlotPort SlotIdentity SlotStable ReceiptWrite BeatWrite HashBus HashLoad RoundWrite FoldWrite.
Local Notation state := (ContextEnv.(env_t) (fun r => bits (width r))).
Definition finish_path := [false;false;false;false;false;true;true].
Definition subtree_path right := finish_path ++ [false;true;right].
Definition root_path := finish_path ++ [true].
Definition finish_checks (s:state) b k := let h := hash_input s b in
 guard (valid 259 b) false (((guard (valid 259 h) false (guard (phase_is s 0) false
  (guard (phase_is s 1) false (guard (phase_is s 2) false (guard (phase_is s 3) true
  (guard (last_round s) true k))))) && true) && true) && true).
Definition root_test (s:state) := eq_word s.[Hash FrameHash.Node] (Bits.of_nat 2 2).
Definition parent_test (s:state) := eq_word s.[Hash FrameHash.Node] (Bits.of_nat 2 1).
Definition final_pair (s:state) := eq_word s.[Hash FrameHash.Chunk] (Bits.of_nat 2 3).
Definition subtree_checks s b right := finish_checks s b (guard (root_test s) false (guard (parent_test s) true (guard (final_pair s) right true))).
Definition root_checks s b := finish_checks s b (guard (root_test s) true true).
Lemma finish_control (s:state) b : s.[hphase] = Bits.of_nat 3 3 -> valid 259 b = false -> addressed_abort s b = false ->
 Bits.to_N s.[Hash FrameHash.RoundNo] = 6%N -> finish_checks s b true = true /\ classify s b = Quiet.
Proof. intros P Reset NoAbort Six. destruct (phase3_tests _ P) as (P0 & P1 & P2 & P3). destruct (phase3_input _ P) as [Idle Ready].
 assert (Stop:valid 259 (hash_input s b) = false).
 { destruct (hash_fields (Bits.slice 0 256 b) (stop_hash s b) (starting s b) (issued s b)) as [S _].
   refine (eq_trans S _). unfold stop_hash,starting,issued. now rewrite NoAbort,Idle,Ready. }
 pose proof (round_six _ Six) as Last. change (last_round s = true) in Last. split.
 - unfold finish_checks. now rewrite Reset,Stop,P0,P1,P2,P3,Last.
 - unfold classify. now rewrite Reset,NoAbort,Idle,Ready. Qed.
Lemma subtree_control s b right : finish_checks s b true = true -> s.[Hash FrameHash.Node] = Bits.of_nat 2 1 -> final_pair s = right -> subtree_checks s b right = true.
Proof. intros G Node Side. unfold subtree_checks,root_test,parent_test. rewrite Side,Node. destruct right; exact G. Qed.
Lemma root_control s b : finish_checks s b true = true -> s.[Hash FrameHash.Node] = Bits.of_nat 2 2 -> root_checks s b = true.
Proof. intros G Node. unfold root_checks,root_test. rewrite Node. exact G. Qed.
