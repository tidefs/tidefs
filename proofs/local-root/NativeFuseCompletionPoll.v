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

Print Assumptions readable_stop_preempts_a_completion.
Print Assumptions a_lone_completion_needs_no_kernel_request.
Print Assumptions simultaneous_ready_sources_alternate.

(* Expiry supplies a collection turn, never evidence of a selected write. *)
Definition choose_with_expiry stop disconnected kernel socket expired prefer :=
  choose stop disconnected kernel (socket || expired) prefer.

Theorem write_expiry_needs_no_socket_or_kernel_request prefer :
  choose_with_expiry false false false false true prefer = Completion.
Proof. reflexivity. Qed.

Definition may_reply_success settled final_barrier dirty_retired cancelled :=
  settled && final_barrier && dirty_retired && negb cancelled.

Theorem file_sync_success_requires_finished_barrier settled barrier retired cancelled :
  may_reply_success settled barrier retired cancelled = true ->
  settled = true /\ barrier = true /\ retired = true /\ cancelled = false.
Proof.
  destruct settled, barrier, retired, cancelled; simpl; intuition discriminate.
Qed.

Print Assumptions write_expiry_needs_no_socket_or_kernel_request.
Print Assumptions file_sync_success_requires_finished_barrier.

(* The provider may return bytes, but only the owner can qualify them.
   A terminal write or read timeout does not confer any read authority. *)
Definition read_reply_allowed exact_open pinned manifest receipt frame cancelled :=
  exact_open && pinned && manifest && receipt && frame && negb cancelled.

Theorem unqualified_read_never_returns_bytes exact_open pinned manifest receipt frame cancelled :
  read_reply_allowed exact_open pinned manifest receipt frame cancelled = true ->
  exact_open = true /\ pinned = true /\ manifest = true /\ receipt = true /\ frame = true /\ cancelled = false.
Proof.
  destruct exact_open, pinned, manifest, receipt, frame, cancelled; simpl; intuition discriminate.
Qed.

(* The owner does not collect the WRITE result over a live read pin. *)
Definition offer_write_collection read_pinned write_ready :=
  negb read_pinned && write_ready.

Theorem write_does_not_collect_over_read_pin write_ready :
  offer_write_collection true write_ready = false.
Proof. reflexivity. Qed.

Print Assumptions unqualified_read_never_returns_bytes.
Print Assumptions write_does_not_collect_over_read_pin.

(* The application reply and the member operation have independent lives.
   The following states track one submitted read and its physical pin. *)
Inductive ReadCustody := ReadWaiting | ReadDraining | ReadFinished | ReadFenced.
Inductive ReadEvent := ReplyAbandoned | WorkerTerminal | LoseCustody.

Definition read_step custody event :=
  match custody, event with
  | ReadWaiting, ReplyAbandoned => ReadDraining
  | (ReadWaiting | ReadDraining), WorkerTerminal => ReadFinished
  | (ReadWaiting | ReadDraining), LoseCustody => ReadFenced
  | _, _ => custody
  end.

Definition pin_retained custody :=
  match custody with ReadWaiting | ReadDraining => true | _ => false end.
Definition reuse_allowed custody :=
  match custody with ReadFinished => true | _ => false end.

Theorem ending_reply_retains_pin custody :
  pin_retained custody = true ->
  pin_retained (read_step custody ReplyAbandoned) = true.
Proof. destruct custody; simpl; intuition discriminate. Qed.

Theorem live_pin_needs_worker_terminal_before_reuse custody event :
  pin_retained custody = true ->
  reuse_allowed (read_step custody event) = true -> event = WorkerTerminal.
Proof. destruct custody, event; simpl; intuition discriminate. Qed.

Theorem fence_stays_after_late_worker_status :
  reuse_allowed (read_step ReadFenced WorkerTerminal) = false.
Proof. reflexivity. Qed.

Print Assumptions ending_reply_retains_pin.
Print Assumptions live_pin_needs_worker_terminal_before_reuse.
Print Assumptions fence_stays_after_late_worker_status.
