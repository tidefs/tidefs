(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

(* One local Linux FUSE connection. A valid POLL reply of ENOSYS makes
   the kernel select its default regular-file mask on this and later calls.
   Other carriers retain their existing handling of the request. *)
Inductive reply := BadHandle | KernelDefault | DaemonMask.
Definition respond (ordinary_local valid : bool) :=
  if valid then if ordinary_local then KernelDefault else DaemonMask
  else BadHandle.

Definition query (no_poll ordinary_local valid : bool) :=
  if no_poll then (KernelDefault, true)
  else match respond ordinary_local valid with
    | KernelDefault => (KernelDefault, true)
    | other => (other, false)
    end.

Theorem first_local_poll_defaults_and_subsequent_poll_stays_local :
  query false true true = (KernelDefault, true) /\
  query true true true = (KernelDefault, true).
Proof. split; reflexivity. Qed.

Theorem invalid_handle_before_fallback_does_not_change_connection local :
  query false local false = (BadHandle, false).
Proof. reflexivity. Qed.

Theorem other_carrier_keeps_daemon_mask :
  query false false true = (DaemonMask, false).
Proof. reflexivity. Qed.

(* Readiness and actual I/O admission use separate decisions. The default
   ordinary events are IN, RDNORM, OUT and WRNORM; no priority or band event
   is implied, and a poll never changes the open access mode. *)
Inductive mode := ReadOnly | WriteOnly | ReadWrite.
Inductive event := In | RdNorm | Out | WrNorm | Pri | RdBand | WrBand.
Definition ready e :=
  match e with In | RdNorm | Out | WrNorm => true | _ => false end.
Definition io_allowed m writing :=
  match m with ReadOnly => negb writing | WriteOnly => writing | ReadWrite => true end.
Definition poll m e requested : bool * mode := (ready e && requested, m).

Theorem poll_only_reports_requested_normal_readiness m e requested :
  fst (poll m e requested) = true <-> ready e = true /\ requested = true.
Proof. apply andb_true_iff. Qed.

Theorem polling_does_not_change_io_admission m e requested writing :
  io_allowed (snd (poll m e requested)) writing = io_allowed m writing.
Proof. reflexivity. Qed.

Print Assumptions first_local_poll_defaults_and_subsequent_poll_stays_local.
Print Assumptions invalid_handle_before_fallback_does_not_change_connection.
Print Assumptions other_carrier_keeps_daemon_mask.
Print Assumptions poll_only_reports_requested_normal_readiness.
Print Assumptions polling_does_not_change_io_admission.
