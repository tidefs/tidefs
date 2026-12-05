(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CompilerCorrectness.Correctness Compiler CircuitOptimization
  TypedSemantics Lowering.
Require Import FrameVerify.

#[local] Instance tick_name : Show rule_id := {| show _ := "verify_tick" |}.
Definition verify_circuits := compile_scheduler (@opt_constprop _ _ _ _ _ _) rules
  (fun _ => false) schedule.
Theorem verify_tick_compiles (s:ContextEnv.(env_t) R) (io:forall p, Sig_denote (Sigma p)) r :
  interp_circuit (lower_r s) (lower_sigma io) verify_circuits.[r] =
  bits_of_value (interp_cycle io rules schedule s).[r].
Proof. exact (compiler_correct s io lco_constprop schedule rules (fun _ => false) r). Qed.
