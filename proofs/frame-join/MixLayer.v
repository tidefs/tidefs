(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering PrimitiveProperties TypeInference Desugaring.
Require Import FrameHash ReadPort MixRound.
Local Notation state := (ContextEnv.(env_t) (fun r => bits (width r))).
Local Notation act := (LoweredSyntax.action unit string (lower_R R) (lower_Sigma Sigma)).
Definition pair_sig : tsig string := [("ss",bits_t 512);("mm",bits_t 512)].
Definition layer_check diag := tc_action R Sigma tt pair_sig (bits_t 512) (desugar_action tt (layer diag (UVar "ss") (UVar "mm"))).
Definition col_act := Eval vm_compute in (lower_action (extract_success (layer_check false) (eq_refl true <: is_success (layer_check false) = true))).
Definition diag_act := Eval vm_compute in (lower_action (extract_success (layer_check true) (eq_refl true <: is_success (layer_check true) = true))).
Definition pair_ctx (z m:bits 512) : lcontext [512;512] := CtxCons _ z (CtxCons _ m CtxEmpty).
Local Opaque Bits.slice beq_dec vect_app Bits.plus Bits.xor.
Lemma through_bind (s:state) {sig n w} name (a:act sig n) (k:act (n::sig) w) g v r : obs s a g = v -> obs s k (CtxCons _ v g) = r ->
 obs s (LoweredSyntax.Bind name a k) g = r.
Proof. intros <- H. exact H. Qed.
Ltac lane_bind v := eapply (through_bind _ _ _ _ _ v); [reflexivity|].
Lemma column_layer (s:state) z m : obs s col_act (pair_ctx z m) = columns z m.
Proof. unfold col_act. lane_bind (group z m 0 4 8 12 0 1). lane_bind (group z m 1 5 9 13 2 3).
 lane_bind (group z m 2 6 10 14 4 5). lane_bind (group z m 3 7 11 15 6 7).
 unfold columns. reflexivity. Qed.
Lemma diagonal_layer (s:state) z m : obs s diag_act (pair_ctx z m) = diagonals z m.
Proof. unfold diag_act. lane_bind (group z m 0 5 10 15 8 9). lane_bind (group z m 1 6 11 12 10 11).
 lane_bind (group z m 2 7 8 13 12 13). lane_bind (group z m 3 4 9 14 14 15).
 unfold diagonals. reflexivity. Qed.
(* Check the actual round constructor as well as each layer. The diagonal
   half must read the computed columns, not the original state. *)
Definition round_check := tc_action R Sigma tt pair_sig (bits_t 512)
 (desugar_action tt (one_round (UVar "ss") (UVar "mm"))).
Definition round_act := Eval vm_compute in (lower_action (extract_success round_check (eq_refl true <: is_success round_check = true))).
Theorem round_refines (s:state) z m : obs s round_act (pair_ctx z m) = mix_round z m.
Proof. unfold round_act. eapply (through_bind _ _ _ _ _ (columns z m)).
 - exact (column_layer s z m).
 - unfold mix_round. set (k := columns z m). clearbody k.
   lane_bind (group k m 0 5 10 15 8 9). lane_bind (group k m 1 6 11 12 10 11).
   lane_bind (group k m 2 7 8 13 12 13). lane_bind (group k m 3 4 9 14 14 15).
   unfold diagonals. reflexivity. Qed.

Lemma round_read_only : read_only round_act = true. Proof. vm_compute; reflexivity. Qed.
Definition lowered_round := lower_action (extract_success round_check (eq_refl true <: is_success round_check = true)).
Lemma round_action_exact : lowered_round = round_act. Proof. vm_compute; reflexivity. Qed.
Local Opaque round_act pair_ctx mix_round.
(* Strengthen the combinational equation to the lowered execution: a real
   successful action, returning the word-model result in its original context. *)
Theorem round_executes (s:state) io z m : exists out, all_read0 out /\
 LoweredSemantics.interp_action s io (pair_ctx z m) log_empty log_empty lowered_round =
 Some (out,mix_round z m,pair_ctx z m).
Proof. rewrite round_action_exact. destruct (read_only_exec s io round_act round_read_only (pair_ctx z m) log_empty empty_read0) as (out & Clean & Exec).
 exists out. split; [exact Clean|]. rewrite <- (round_refines s z m). exact Exec. Qed.
