(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics TypedSemantics LoweredSemantics SemanticProperties Lowering
  CompilerCorrectness.LoweringCorrectness.
Require Import FrameVerify RegisterFrame SlotIdentity VerifyCircuit.
Local Notation state := (ContextEnv.(env_t) (fun r => bits (width r))).
Local Notation journal := (CLog width ContextEnv).
Local Notation ev := LoweredSemantics.interp_action.
Definition low_sample := lower_action checked_sample.
Definition low_capture := lower_action checked_capture.
Definition low_advance := lower_action checked_advance.
Local Opaque checked_sample checked_capture checked_advance.
Lemma rule_shape : lower_action tick = LoweredSyntax.Bind "sample" low_sample (LoweredSyntax.Seq low_capture low_advance).
Proof. unfold low_sample, low_capture, low_advance, tick. reflexivity. Qed.
Lemma reads_frame (l:journal) : latest_write (reads l) Command = latest_write l Command.
Proof. unfold reads. repeat (rewrite latest_write_cons_neq by discriminate). reflexivity. Qed.
Section Cycle.
Context (s:state) (io:forall p, CSig_denote (lower_Sigma Sigma p)).
Definition input : option (journal * bits 1726 * lcontext []) := ev s io CtxEmpty log_empty log_empty low_sample.
Definition fire : option journal := LoweredSemantics.interp_rule s io log_empty (lower_action tick).
(* A blocked atomic rule stutters even if a subaction provisionally wrote a
   register. Both the sample and the commit test below are from this rule. *)
Definition next_word := match input, fire with
 | Some (_,bus,_), Some _ => if load s bus then payload bus else s.[Command]
 | _, _ => s.[Command] end.
Local Notation framed := (@frame_write unit string reg port _ (lower_R R) (lower_Sigma Sigma) Command ContextEnv s io).
Local Opaque low_sample low_advance load payload reads may_write log_cons latest_write.
Lemma committed_word final : fire = Some final -> exists l bus,
 input = Some (l,bus,CtxEmpty) /\ latest_write final Command = if load s bus then Some (payload bus) else None.
Proof.
  unfold fire. rewrite rule_shape. intro H.
  destruct (@fire_pieces unit string reg port (lower_R R) (lower_Sigma Sigma) ContextEnv s io 1726
    "sample" low_sample low_capture low_advance final H) as (l & bus & k & ctx & w & ctx' & A & B & C).
  exists l,bus. split; [exact A|].
  transitivity (latest_write k Command); [exact (framed low_advance advance_framed ctx log_empty k final w ctx' C)|].
  pose proof (framed low_sample sample_framed CtxEmpty log_empty log_empty l bus CtxEmpty A) as S.
  rewrite latest_write_empty in S. pose proof (capture_exact s io bus l) as Cap.
  pose proof (eq_trans (eq_sym Cap) B) as Run. clear Cap A B C H.
  destruct (load s bus); [destruct (may_write log_empty (reads l) P0 Command)|]; try discriminate.
  - injection Run as E. rewrite <- E, latest_write_cons_eq. reflexivity.
  - injection Run as E. now rewrite <- E, reads_frame.
Qed.
Lemma low_cycle_word : (LoweredSemantics.interp_cycle io (fun r => lower_action (rules r)) schedule s).[Command] = next_word.
Proof.
  unfold LoweredSemantics.interp_cycle. rewrite getenv_commit_update.
  change (match latest_write (match fire with Some l => log_app l log_empty | None => log_empty end) Command with
          Some x => x | None => s.[Command] end = next_word).
  unfold next_word. destruct fire as [final|] eqn:F.
  - destruct (committed_word _ F) as (l & bus & I & W).
    rewrite latest_write_app, latest_write_empty, I, W. now destruct (load s bus).
  - rewrite latest_write_empty. destruct input as [[[? ?] ?]|]; reflexivity.
Qed.
End Cycle.

Theorem compiled_command_word (s:ContextEnv.(env_t) R) (io:forall p, Sig_denote (Sigma p)) :
  interp_circuit (lower_r s) (lower_sigma io) verify_circuits.[Command] = next_word (lower_r s) (lower_sigma io).
Proof.
  pose proof (f_equal (fun regs:state => regs.[Command]) (cycle_lowering_correct s io rules schedule)) as Step.
  exact (eq_trans (verify_tick_compiles s io Command) (eq_trans
    (eq_sym (lower_r_eqn (TypedSemantics.interp_cycle io rules schedule s) Command))
    (eq_trans (eq_sym Step) (low_cycle_word (lower_r s) (lower_sigma io))))).
Qed.
