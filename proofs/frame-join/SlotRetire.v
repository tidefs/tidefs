(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics SemanticProperties Lowering
  CompilerCorrectness.LoweringCorrectness.
Require Import FrameVerify ReadPort SlotPort SlotIdentity SlotCycle SlotHold SlotRelease VerifyCircuit.
Local Notation state := (ContextEnv.(env_t) (fun r => bits (width r))).
Local Notation journal := (CLog width ContextEnv).
Local Notation clean := (@all_read0 reg width ContextEnv).
Local Notation ev := LoweredSemantics.interp_action.
Definition release_requested (w:bits 455) (b:bits 1726) :=
 valid 259 b || (valid 387 w && valid 256 b).
Lemma handshake_bits {A:Type} (reset valid take:bool) (drop ordinary:A) :
 reset || (valid && take) = true -> valid && negb (take || reset) = false /\
 (if reset || valid then drop else ordinary) = drop.
Proof. destruct reset, valid, take; cbn; intuition discriminate. Qed.
Lemma releasing w b : release_requested w b = true ->
 backpressure w b = false /\ sample_word w b = release_word.
Proof. exact (handshake_bits _ _ _ _ _). Qed.
Lemma release_no_load (s:state) : load s release_word = false.
Proof. unfold load. destruct (open_slot s); reflexivity. Qed.
Local Opaque low_capture low_advance low_sample checked_work checked_release.
Lemma compose_input (s:state) (io:forall p, CSig_denote (lower_Sigma Sigma p))
 (a:LoweredSyntax.action unit string (lower_R R) (lower_Sigma Sigma) [] 1726)
 (x y:LoweredSyntax.action unit string (lower_R R) (lower_Sigma Sigma) [1726] 0) l b k out :
 ev s io CtxEmpty log_empty log_empty a = Some(l,b,CtxEmpty) ->
 ev s io (sample_ctx b) log_empty l x = Some(k,Ob,sample_ctx b) ->
 ev s io (sample_ctx b) log_empty k y = Some(out,Ob,sample_ctx b) ->
 LoweredSemantics.interp_rule s io log_empty (LoweredSyntax.Bind "sample" a (LoweredSyntax.Seq x y)) = Some out.
Proof.
 intros A B C. unfold LoweredSemantics.interp_rule. cbn [LoweredSemantics.interp_action].
 rewrite A. cbn [opt_bind]. unfold sample_ctx in B,C. rewrite B. cbn [opt_bind]. rewrite C. reflexivity.
Qed.
Lemma fire_on_input (s:state) (io:forall p, CSig_denote (lower_Sigma Sigma p)) l b k out :
 input s io = Some(l,b,CtxEmpty) ->
 ev s io (sample_ctx b) log_empty l low_capture = Some(k,Ob,sample_ctx b) ->
 ev s io (sample_ctx b) log_empty k low_advance = Some(out,Ob,sample_ctx b) -> fire s io = Some out.
Proof. unfold fire. rewrite rule_shape. exact (compose_input s io _ _ _ l b k out). Qed.
Section Transfer.
Context (s:state) (io:forall p, CSig_denote (lower_Sigma Sigma p)).
Local Notation released := (release_requested (offer s) (io VerifyIO (offer s)) = true).
Local Transparent low_capture low_advance.
Lemma fired_release : released -> exists l, clean l /\ fire s io = Some (release_log (reads l)).
Proof.
 intro T. destruct (releasing _ _ T) as (P & W). destruct (callback_exact s io) as (l & L & A).
 cbv zeta in A. rewrite P,W in A. exists l. split; [assumption|].
 eapply (fire_on_input _ _ l release_word (reads l)); [exact A| |].
 - unfold low_capture. rewrite capture_exact,release_no_load. reflexivity.
 - change (ev s io (sample_ctx release_word) log_empty (reads l) (lower_action checked_release) = Some(release_log (reads l),Ob,sample_ctx release_word)).
   apply release_exec,capture_reads_clean,L.
Qed.
End Transfer.

(* Empty slots advertise start-ready, never the old terminal result. *)
Definition idle_offer := Bits.of_N 455 (2^389 + 6*2^256)%N.
Lemma observed_available (s:state) : Bits.single (obs s (lower_action checked_available) CtxEmpty) = open_slot s.
Proof. reflexivity. Qed.
Local Opaque checked_available busy_status.
Lemma open_offer (s:state) : open_slot s = true -> offer s = idle_offer.
Proof.
 intro Open. assert (S : status s = idle_status).
 { unfold status,stat,closed_status. cbn [lower_action obs]. rewrite observed_available,Open. reflexivity. }
 rewrite offered_word. unfold offered_tag, offered_ticket, has_result. rewrite S. reflexivity.
Qed.
Lemma committed_release (s:state) (l:journal) : let u := commit_update s (log_app (release_log l) log_empty) in
 open_slot u = true /\ u.[ReceiptSeen] = Ob~0.
Proof.
 cbv zeta. unfold open_slot. rewrite !getenv_commit_update, !latest_write_app, !latest_write_empty.
 unfold release_log,zero_write.
 repeat first [rewrite latest_write_cons_eq | rewrite latest_write_cons_neq by discriminate].
 split; reflexivity.
Qed.
Lemma single_tick_commit (s:state) (io:forall p, CSig_denote (lower_Sigma Sigma p))
 (rs:rule_id -> LoweredSyntax.rule unit string (lower_R R) (lower_Sigma Sigma)) j :
 LoweredSemantics.interp_rule s io log_empty (rs Tick) = Some j ->
 LoweredSemantics.interp_cycle io rs schedule s = commit_update s (log_app j log_empty).
Proof. intro F. exact (f_equal (fun result : option journal => commit_update s
     (match result with Some l => log_app l log_empty | None => log_empty end)) F). Qed.
Lemma retired_tick (s:state) (io:forall p, CSig_denote (lower_Sigma Sigma p)) :
 release_requested (offer s) (io VerifyIO (offer s)) = true ->
 let u := LoweredSemantics.interp_cycle io (fun r => lower_action (rules r)) schedule s in
 offer u = idle_offer /\ u.[ReceiptSeen] = Ob~0.
Proof.
 intro T. destruct (fired_release s io T) as (l & _ & F). cbv zeta.
 rewrite (single_tick_commit s io (fun r => lower_action (rules r)) _ F).
 destruct (committed_release s (reads l)) as [Open Clear]. split; [apply open_offer|]; assumption.
Qed.
Definition compiled_state (s:ContextEnv.(env_t) R) (io:forall p, Sig_denote (Sigma p)) : state :=
 ContextEnv.(create) (fun r => interp_circuit (lower_r s) (lower_sigma io) verify_circuits.[r]).
Lemma circuit_cycle (s:ContextEnv.(env_t) R) io :
 compiled_state s io = LoweredSemantics.interp_cycle (lower_sigma io) (fun r => lower_action (rules r)) schedule (lower_r s).
Proof.
 rewrite cycle_lowering_correct. apply (equiv_eq ContextEnv). intro r.
 unfold compiled_state. rewrite getenv_create. exact (eq_trans (verify_tick_compiles s io r)
    (eq_sym (lower_r_eqn (TypedSemantics.interp_cycle io rules schedule s) r))).
Qed.
Theorem compiled_retirement (s:ContextEnv.(env_t) R) (io:forall p, Sig_denote (Sigma p)) :
 let word := offer (lower_r s) in let reply := lower_sigma io VerifyIO word in
 release_requested word reply = true ->
 offer (compiled_state s io) = idle_offer /\ (compiled_state s io).[ReceiptSeen] = Ob~0.
Proof. intro word. intro reply. intro T. rewrite circuit_cycle. exact (retired_tick (lower_r s) (lower_sigma io) T). Qed.
