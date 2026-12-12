(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool.
Import ListNotations.
(* A hangup contains neither a requested geometry nor device authority.
   The signal interpreter can only log a refusal, latch shutdown, wake its
   own waiter, or do nothing. Device I/O is not one of its effects. *)
Inductive event := Hangup | Terminate | Interrupt | Wake.
Inductive action := RefuseResize | RequestShutdown | FinishWaiter | Ignore.
Definition choose e (finishing:bool) := match e with Hangup=>RefuseResize
 | Terminate|Interrupt=>RequestShutdown | Wake=>if finishing then FinishWaiter else Ignore end.
Record state := S { disk:nat; capacity:nat; peers:list(nat*nat); stopping:bool; waiting:bool }.
Definition step s e finishing := match choose e finishing with
 | RequestShutdown=>S (disk s) (capacity s) (peers s) true (waiting s)
 | FinishWaiter=>S (disk s) (capacity s) (peers s) (stopping s) false
 | _=>s end.
Theorem hangup_no_effect s f : step s Hangup f=s. Proof. reflexivity. Qed.
Theorem external_wake_no_effect s : step s Wake false=s. Proof. reflexivity. Qed.
Theorem waiter_finish_only e f : choose e f=FinishWaiter <-> e=Wake /\ f=true.
Proof. destruct e,f;cbn;intuition congruence. Qed.
Theorem shutdown_latches s e f : stopping (step s e f) =
 (stopping s || match e with Terminate | Interrupt => true | _ => false end).
Proof. destruct s as [i c p b w],e,f,b;reflexivity. Qed.
Theorem signal_trace_preserves_devices xs s : let after:=fold_left (fun s x=>step s (fst x) (snd x)) xs s in
 (disk after,capacity after,peers after)=(disk s,capacity s,peers s).
Proof. revert s;induction xs as [|[e f] xs IH];intros;cbn;[reflexivity|rewrite IH;destruct e,f;reflexivity]. Qed.

(* Platform premises: a worker keeps the stop-signal mask it inherits at
   creation. A process-directed stop can take the default path on any
   unmasked worker; with all other threads masked, the waiter consumes it.
   This models routing eligibility, not kernel scheduling or drain I/O. *)
Definition masks_at_serve (before after : nat) : list bool :=
  repeat false before ++ repeat true after.

Inductive process_stop_route (worker_masks : list bool) :=
| ToWaiter : process_stop_route worker_masks
| BypassWaiter : In false worker_masks -> process_stop_route worker_masks.

Definition routed_stop {masks} (route : process_stop_route masks) s e :=
  match route with
  | ToWaiter _ => Some (step s e false)
  | BypassWaiter _ _ => None
  end.

Theorem mask_before_workers_latches_stop count s e
    (route : process_stop_route (masks_at_serve 0 count)) :
  e = Terminate \/ e = Interrupt ->
  exists after, routed_stop route s e = Some after /\ stopping after = true.
Proof.
  intros [-> | ->]; destruct route as [| unmasked].
  - eexists; split; [reflexivity | destruct s; reflexivity].
  - exfalso. pose proof (repeat_spec count true false unmasked) as impossible. discriminate.
  - eexists; split; [reflexivity | destruct s; reflexivity].
  - exfalso. pose proof (repeat_spec count true false unmasked) as impossible. discriminate.
Qed.

Theorem worker_started_before_mask_can_bypass before after s :
  exists route : process_stop_route (masks_at_serve (Datatypes.S before) after),
    routed_stop route s Terminate = None.
Proof.
  assert (unmasked : In false (masks_at_serve (Datatypes.S before) after)) by (left; reflexivity).
  exists (BypassWaiter _ unmasked). reflexivity.
Qed.

(* Ordinary attach with kernel safe-stop support. After a foreground
   signal or attach-client disconnect, a refused stop leaves the queue
   serving. This also applies to ordinary local mounted-owner shutdown.
   Loss of clustered authority is outside this machine. Only successful
   kernel stop excludes openers and permits drain. Device identity and
   opener detection are kernel premises. The
   final close includes backend flush and disk removal; a standalone owner
   must also export the Pool labels. *)
Inductive close_stage := Serving | StopPending | Draining | Exported.
Inductive stop_event := Signal | ClientDisconnected | LocalOwnerShutdown
                     | Busy | StopFailed | Stopped | Closed.
Definition standalone_step s e :=
  match s, e with
  | Serving, (Signal | ClientDisconnected | LocalOwnerShutdown) => StopPending
  | StopPending, StopFailed => Serving
  | StopPending, Stopped => Draining
  | Draining, Closed => Exported
  | _, _ => s
  end.

Theorem signal_and_busy_leave_the_queue_serving :
  standalone_step Serving Signal = StopPending /\
  standalone_step Serving ClientDisconnected = StopPending /\
  standalone_step Serving LocalOwnerShutdown = StopPending /\
  standalone_step StopPending Busy = StopPending /\
  standalone_step StopPending StopFailed = Serving.
Proof. repeat split. Qed.

Theorem pending_stop_has_no_close_authority e :
  e <> Stopped ->
  standalone_step StopPending e = StopPending \/
  standalone_step StopPending e = Serving.
Proof. destruct e; cbn; intuition. Qed.

Theorem exported_standalone_needs_kernel_stop events :
  ~ In Stopped events ->
  fold_left standalone_step events Serving <> Exported.
Proof.
  assert (live : forall events s, ~ In Stopped events ->
    s = Serving \/ s = StopPending ->
    fold_left standalone_step events s <> Exported).
  { clear events. intro trail. induction trail as [| e trail IH];
      intros s missing [-> | ->]; cbn.
    - discriminate.
    - discriminate.
    - apply IH.
      + intro later. apply missing. right. exact later.
      + destruct e; cbn; auto.
    - apply IH.
      + intro later. apply missing. right. exact later.
      + destruct e; cbn; auto. exfalso. apply missing. left. reflexivity. }
  intros absent. apply live; auto.
Qed.

(* The standalone CLI probes before obtaining Pool custody. Both named
   routes also check their own serving control fd before device creation or
   recovery. These observations refer to host capabilities, not disk flags.
   Refusal itself neither opens a new disk nor claims a Pool. *)
Inductive named_route := StandaloneNamed | OwnerNamed.
Inductive named_admission := RefuseBeforeCustody | RefuseBeforeDisk | AdmitNamedDisk.
Definition named_attach route (preflight serving_fd : bool) :=
  match route with
  | StandaloneNamed =>
      if preflight then if serving_fd then AdmitNamedDisk else RefuseBeforeDisk
      else RefuseBeforeCustody
  | OwnerNamed =>
      if preflight then if serving_fd then AdmitNamedDisk else RefuseBeforeDisk
      else RefuseBeforeCustody
  end.

Theorem unsupported_standalone_keeps_pool_unclaimed serving_fd :
  named_attach StandaloneNamed false serving_fd = RefuseBeforeCustody.
Proof. reflexivity. Qed.

Theorem named_disk_requires_safe_stop_on_serving_fd route preflight serving_fd :
  named_attach route preflight serving_fd = AdmitNamedDisk -> serving_fd = true.
Proof. destruct route, preflight, serving_fd; simpl; congruence. Qed.

(* The live owner checks support before recording an attachment. Only a
   reserved carrier can contribute a later close result to Pool export. *)
Definition reserve_named_attachment (safe_stop : bool) (active : nat) :=
  if safe_stop then Datatypes.S active else active.

Theorem unsupported_owner_probe_keeps_attachment_roster active :
  reserve_named_attachment false active = active.
Proof. reflexivity. Qed.

(* The standalone Pool owner counts dispatches that can touch the shared
   runtime. Opening a connection is not admission. Export itself, and the
   attach and detach paths already covered by disk custody, are not counted.
   After closing admission, a successful handoff needs zero counted requests
   as well as a clean carrier close. This does not assume I/O can be timed out. *)
Inductive admin_gate := Accepting | AdmissionClosed.

Definition admit_admin gate (running : nat) : option nat :=
  match gate with
  | Accepting => Some (Datatypes.S running)
  | AdmissionClosed => None
  end.

Definition can_release_pool gate (running : nat) (carriers_clean : bool) :=
  match gate, running with
  | AdmissionClosed, O => carriers_clean
  | _, _ => false
  end.

Theorem no_admin_admission_after_close running :
  admit_admin AdmissionClosed running = None.
Proof. reflexivity. Qed.

Theorem standalone_handoff_requires_closed_empty_admission gate running clean :
  can_release_pool gate running clean = true ->
  gate = AdmissionClosed /\ running = O /\ clean = true.
Proof. destruct gate, running; simpl; intuition discriminate. Qed.

Theorem one_admitted_admin_holds_pool_until_terminal clean :
  admit_admin Accepting O = Some (Datatypes.S O) /\
  can_release_pool AdmissionClosed (Datatypes.S O) clean = false /\
  can_release_pool AdmissionClosed (pred (Datatypes.S O)) clean = clean.
Proof. repeat split. Qed.
