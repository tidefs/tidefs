(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List.
Require Import MountedAcknowledgedPrefix MountedTruncateIsolation.
Import ListNotations.
Section EntryPoints.
Context {operation : Type}.
Variable truncate : operation.
Inductive ingress := SetSize | OpenExisting | CreateExisting.

(* This refinement applies only when resolution has found the same
   nonempty committed regular inode, not to buffered content or creation. *)
Definition resolved_entry (_ : ingress) owner drain result :=
  isolate truncate owner drain result.

Theorem no_entry_starts_after_refused_drain entry owner result :
  resolved_entry entry owner RefusedBeforeSelection result = owner.
Proof. reflexivity. Qed.

Theorem all_resolved_entries_preserve_prior_work entry owner :
  visible (resolved_entry entry owner VerifiedSelection RefusedBeforeSelection) = visible owner.
Proof. apply (isolated_refusal_keeps_acknowledged_prefix truncate owner). Qed.
End EntryPoints.
