(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

(* The probe observes the committed catalog without replay or label writes.
   A separate writable open can resume only with a complete predecessor
   roster and an authenticated, active, writable filesystem root. *)
Definition can_resume requested_writable full_roster root_verified readonly :=
  requested_writable && full_roster && root_verified && negb readonly.

Theorem resume_requires_writable_authority requested roster verified readonly :
  can_resume requested roster verified readonly = true ->
  requested = true /\ roster = true /\ verified = true /\ readonly = false.
Proof. destruct requested, roster, verified, readonly; simpl; intuition discriminate. Qed.
