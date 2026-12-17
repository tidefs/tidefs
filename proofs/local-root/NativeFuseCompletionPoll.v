(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

Inductive turn := Idle | Stop | Kernel | Completion.

(* Inputs are a single poll observation; kernel_term includes disconnect.
   Completion readiness permits collection, not a reply or publication. *)
Definition choose (stop kernel_term kernel completion prefer_kernel : bool) :=
  if stop then Stop else
  if kernel_term then Kernel else
  if completion && negb (kernel && prefer_kernel) then Completion else
  if kernel then Kernel else Idle.

Theorem readable_stop_preempts_a_completion kernel_term kernel completion prefer :
  choose true kernel_term kernel completion prefer = Stop.
Proof. reflexivity. Qed.

Theorem kernel_disconnect_preempts_a_completion kernel completion prefer :
  choose false true kernel completion prefer = Kernel.
Proof. reflexivity. Qed.

Theorem a_lone_completion_needs_no_kernel_request prefer :
  choose false false false true prefer = Completion.
Proof. reflexivity. Qed.

Definition prefer_next t :=
  match t with Completion => true | _ => false end.

Theorem simultaneous_ready_sources_alternate prefer :
  let first := choose false false true true prefer in
  let next := choose false false true true (prefer_next first) in
  (first = Kernel /\ next = Completion) \/ (first = Completion /\ next = Kernel).
Proof. destruct prefer; cbn; auto. Qed.

Definition completion_event (fd_ready expired : bool) := fd_ready || expired.

Theorem an_idle_expiration_needs_no_fd prefer :
  choose false false false (completion_event false true) prefer = Completion.
Proof. reflexivity. Qed.

Theorem stop_still_preempts_expiration kernel_term kernel fd_ready prefer :
  choose true kernel_term kernel (completion_event fd_ready true) prefer = Stop.
Proof. reflexivity. Qed.

Print Assumptions an_idle_expiration_needs_no_fd.
Print Assumptions stop_still_preempts_expiration.
Print Assumptions readable_stop_preempts_a_completion.
Print Assumptions a_lone_completion_needs_no_kernel_request.
Print Assumptions simultaneous_ready_sources_alternate.
