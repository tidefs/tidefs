(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics SemanticProperties Lowering
  CompilerCorrectness.LoweringCorrectness.
Require Import FrameVerify ReadPort SlotPort SlotIdentity SlotCycle VerifyCircuit.
Local Notation state := (ContextEnv.(env_t) (fun r => bits (width r))).
Local Notation journal := (CLog width ContextEnv).
Local Notation clean := (@all_read0 reg width ContextEnv).
Local Notation ev := LoweredSemantics.interp_action.

(* The reads before capture neither conflict with a release write nor mask it. *)
Lemma read_log_writable (l:journal) r : clean l -> may_write log_empty l P0 r = true.
Proof. intro H. unfold may_write. rewrite !log_existsb_app, !log_existsb_empty.
 rewrite !(H _ _ eq_refl). reflexivity. Qed.
Lemma other_writable (l:journal) r (v:bits (width r)) dst : dst <> r ->
 may_write log_empty (log_cons r (LE LogWrite P0 v) l) P0 dst = may_write log_empty l P0 dst.
Proof. intro H. unfold may_write. rewrite !log_existsb_app. unfold log_existsb.
 now rewrite !log_cons_neq by assumption. Qed.
Lemma capture_reads_clean (l:journal) : clean l -> clean (reads l).
Proof. intro H. unfold reads. repeat apply cons_read0. exact H. Qed.
Definition zero_write r (l:journal) : journal := log_cons r (LE LogWrite P0 (@Bits.zeroes (width r))) l.
Definition release_log l := zero_write ReceiptSeen (zero_write Aborted (zero_write Refused
  (zero_write BadSize (zero_write hphase l)))).
Definition put_zero (r:reg) : LoweredSyntax.action unit string (lower_R R) (lower_Sigma Sigma) [1726] 0 :=
 LoweredSyntax.Write P0 r (LoweredSyntax.Const (@Bits.zeroes (width r))).
Lemma release_shape : lower_action checked_release =
 LoweredSyntax.Seq (LoweredSyntax.Seq (LoweredSyntax.Seq
 (LoweredSyntax.Seq (put_zero hphase) (put_zero BadSize)) (put_zero Refused))
 (put_zero Aborted)) (put_zero ReceiptSeen).
Proof. reflexivity. Qed.
Section Exec.
Context (s:state) (io:forall p, CSig_denote (lower_Sigma Sigma p)).
Local Notation g := (sample_ctx release_word).
Local Opaque may_write log_cons.
Lemma release_exec l : clean l ->
 ev s io g log_empty l (lower_action checked_release) = Some(release_log l,Ob,g).
Proof.
 intro H. unfold release_log, zero_write.
 rewrite release_shape. cbn [put_zero LoweredSemantics.interp_action opt_bind].
 repeat match goal with |- context[if ?guard then _ else _] =>
   let E := fresh in assert (E:guard=true) by
    (repeat rewrite other_writable by discriminate; apply read_log_writable,H);
   rewrite E; cbn [opt_bind] end.
 reflexivity.
Qed.
End Exec.
