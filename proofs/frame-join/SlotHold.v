(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics SemanticProperties Lowering CompilerCorrectness.LoweringCorrectness.
Require Import FrameVerify ReadPort SlotIdentity SlotCycle SlotPort VerifyCircuit.
Local Notation state := (ContextEnv.(env_t) (fun r => bits (width r))).
Local Notation ev := LoweredSemantics.interp_action.
Definition backpressure (word:bits 455) (reply:bits 1726) :=
 valid 387 word && negb (valid 256 reply || valid 259 reply).
Definition sample_word (word:bits 455) (reply:bits 1726) :=
 if valid 259 reply || valid 387 word then release_word else reply.
Definition reply_ctx (word:bits 455) (reply:bits 1726) : lcontext [1726;455] :=
 CtxCons 1726 reply (CtxCons 455 word CtxEmpty).
Local Notation journal := (CLog width ContextEnv).
Lemma reply_exact (s:state) io (l:journal) word reply :
 ev s io (reply_ctx word reply) log_empty l (lower_action checked_reply) =
 if backpressure word reply then None else Some(l,sample_word word reply,reply_ctx word reply).
Proof.
 change ((if backpressure word reply then None else if valid 259 reply || valid 387 word
     then Some(l,release_word,reply_ctx word reply) else Some(l,reply,reply_ctx word reply)) =
   (if backpressure word reply then None else Some(l,sample_word word reply,reply_ctx word reply))).
 unfold sample_word. destruct (backpressure word reply), (valid 259 reply || valid 387 word); reflexivity.
Qed.
Local Opaque checked_reply checked_offer.
Lemma callback_exact (s:state) (io:forall p, CSig_denote (lower_Sigma Sigma p)) : exists l:journal, @all_read0 reg width ContextEnv l /\ let word := offer s in let reply := io VerifyIO word in
 input s io = if backpressure word reply then None else Some (l,sample_word word reply,CtxEmpty).
Proof.
 pose proof (@read_only_exec unit string reg port (lower_R R) (lower_Sigma Sigma)
   ContextEnv s io _ [] 455 (lower_action checked_offer) offer_read_only CtxEmpty log_empty
   (@empty_read0 reg (lower_R R) ContextEnv)) as observation.
 destruct observation as [l pair]. destruct pair as [L E]. exists l. split; [exact L|].
 unfold input, low_sample, checked_sample. cbn [lower_action LoweredSemantics.interp_action].
 match goal with |- opt_bind ?arg ?fn = _ => refine (eq_trans (f_equal (fun x => opt_bind x fn) E) _) end. cbn [opt_bind cassoc chd lower_member member_map ctl].
 change ((let/opt3 k,w,g := (let/opt3 k,w,g := ev s io (reply_ctx (offer s) (io VerifyIO (offer s))) log_empty l (lower_action checked_reply) in Some (k,w,ctl g)) in Some (k,w,ctl g)) = (if backpressure (offer s) (io VerifyIO (offer s)) then None else Some(l,sample_word (offer s) (io VerifyIO (offer s)),CtxEmpty))).
 rewrite reply_exact. destruct (backpressure _ _); reflexivity.
Qed.

(* Split the one-rule scheduler without unfolding the verifier datapath. *)
Lemma failed_tick (s:state) (io:forall p, CSig_denote (lower_Sigma Sigma p))
 (rs:rule_id -> LoweredSyntax.rule unit string (lower_R R) (lower_Sigma Sigma)) :
 LoweredSemantics.interp_rule s io log_empty (rs Tick) = None ->
 LoweredSemantics.interp_cycle io rs schedule s = s.
Proof.
 intro F. unfold LoweredSemantics.interp_cycle, LoweredSemantics.interp_scheduler, schedule.
 cbn [LoweredSemantics.interp_scheduler'].
 refine (eq_trans (f_equal (fun result : option journal => commit_update s
     (match result with Some l => log_app l log_empty | None => log_empty end)) F) _).
 apply commit_update_empty.
Qed.
Local Opaque offer input backpressure tick.
Lemma stalled_state (s:state) (io:forall p, CSig_denote (lower_Sigma Sigma p)) :
 backpressure (offer s) (io VerifyIO (offer s)) = true ->
 LoweredSemantics.interp_cycle io (fun r => lower_action (rules r)) schedule s = s.
Proof.
 intro P. destruct (callback_exact s io) as (l & _ & I). cbv zeta in I. rewrite P in I.
 assert (F : fire s io = None).
 { destruct (fire s io) as [k|] eqn:K; [|reflexivity].
   destruct (committed_word s io _ K) as (j & b & A & _). rewrite I in A. discriminate. }
 apply failed_tick. exact F.
Qed.
Theorem compiled_stall (s:ContextEnv.(env_t) R) (io:forall p, Sig_denote (Sigma p)) :
 let word := offer (lower_r s) in backpressure word (lower_sigma io VerifyIO word) = true -> forall r,
 interp_circuit (lower_r s) (lower_sigma io) verify_circuits.[r] = bits_of_value s.[r].
Proof.
 intros word P r. pose proof (stalled_state (lower_r s) (lower_sigma io) P) as H.
 pose proof (eq_trans (eq_sym (cycle_lowering_correct s io rules schedule)) H) as K.
 pose proof (f_equal (fun regs:state => regs.[r]) K) as Step.
 exact (eq_trans (verify_tick_compiles s io r) (eq_trans
   (eq_sym (lower_r_eqn (TypedSemantics.interp_cycle io rules schedule s) r))
   (eq_trans Step (lower_r_eqn s r)))).
Qed.
