(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import TypedSemantics LoweredSemantics SemanticProperties Lowering
  CompilerCorrectness.LoweringCorrectness.
Require Import FrameVerify RegisterFrame.
Local Notation state := (ContextEnv.(env_t) (fun r => bits (width r))).
Local Notation journal := (CLog width ContextEnv).
Local Notation eval := LoweredSemantics.interp_action.
Definition open_slot (s:state) :=
  negb (Bits.single s.[BadSize] || Bits.single s.[Refused] || Bits.single s.[Aborted]) &&
  beq_dec s.[hphase] (Bits.of_nat 3 0).
Definition load (s:state) (bus:bits 1726) := open_slot s && Bits.single (Bits.slice 258 1 bus) &&
  negb (Bits.single (Bits.slice 259 1 bus)).
Definition payload := @Bits.slice 1726 267 945.
Lemma sample_framed : untouched Command (lower_action checked_sample) = true.
Proof. vm_compute. reflexivity. Qed.
Lemma advance_framed : untouched Command (lower_action checked_advance) = true.
Proof. vm_compute. reflexivity. Qed.
Definition sample_ctx (bus:bits 1726) : lcontext [1726] := CtxCons 1726 bus CtxEmpty.
Section Cycle.
Context (s:state) (io:forall p, CSig_denote (lower_Sigma Sigma p)).
Local Notation ev := (eval s io).
Definition reads (l:journal) := log_cons hphase (LE LogRead P0 tt)
 (log_cons Aborted (LE LogRead P0 tt) (log_cons Refused (LE LogRead P0 tt) (log_cons BadSize (LE LogRead P0 tt) l))).
Lemma capture_exact bus l : ev (sample_ctx bus) log_empty l (lower_action checked_capture) =
 if load s bus then
  if may_write log_empty (reads l) P0 Command then
    Some (log_cons Command (LE LogWrite P0 (payload bus)) (reads l), Ob, sample_ctx bus)
  else None
 else Some (reads l, Ob, sample_ctx bus).
Proof. reflexivity. Qed.
End Cycle.
