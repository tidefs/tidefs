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

(* Projection records must match their manifest and be copied to the exact
   successor primary. A destination conflict does not authorize an overwrite.
   Each durable step is observed before the next; a crash before detach still
   selects the predecessor roster, whose projection remains intact. *)
Inductive projection_phase := SourceOnly | RecordsStable | ManifestStable | Detached.

Definition recover_projection phase :=
  match phase with Detached => ManifestStable | _ => SourceOnly end.

Definition can_publish_projection_manifest phase verified matching_destination :=
  match phase with
  | RecordsStable => verified && matching_destination
  | _ => false
  end.

Definition can_detach_projection phase unchanged_inventory exact_readback roots_stable :=
  match phase with
  | ManifestStable => unchanged_inventory && exact_readback && roots_stable
  | _ => false
  end.

Theorem projection_manifest_requires_stable_records phase verified matching_destination :
  can_publish_projection_manifest phase verified matching_destination = true ->
  phase = RecordsStable /\ verified = true /\ matching_destination = true.
Proof. destruct phase, verified, matching_destination; simpl; intuition discriminate. Qed.

Theorem projection_detach_requires_exact_stable_projection phase inventory readback roots :
  can_detach_projection phase inventory readback roots = true ->
  phase = ManifestStable /\ inventory = true /\ readback = true /\ roots = true.
Proof. destruct phase, inventory, readback, roots; simpl; intuition discriminate. Qed.

Theorem incomplete_projection_crash_keeps_source phase :
  phase <> Detached -> recover_projection phase = SourceOnly.
Proof. destruct phase; simpl; intuition. Qed.

(* The append result must describe the exact receipt on the sole survivor.
   Reuse represents an already durable record, not a bypass of pending strict
   store work. Nothing below authorizes dropping subsequent owner barriers. *)
Definition exact_evacuation_flush scoped append_synced same_frontier strict_work :=
  scoped && append_synced && same_frontier && negb strict_work.

Definition select_evacuated_receipt append_ok reuse strict_ok readback_ok :=
  append_ok && (reuse || strict_ok) && readback_ok.

Theorem reuse_requires_exact_synced_append scoped synced exact pending :
  exact_evacuation_flush scoped synced exact pending = true ->
  scoped = true /\ synced = true /\ exact = true /\ pending = false.
Proof. destruct scoped, synced, exact, pending; simpl; intuition discriminate. Qed.

Theorem unresolved_work_requires_strict_sync scoped synced frontier append_ok strict_ok readback :
  select_evacuated_receipt append_ok (exact_evacuation_flush scoped synced frontier true) strict_ok readback = true ->
  strict_ok = true.
Proof. destruct scoped, synced, frontier, append_ok, strict_ok, readback; simpl; intuition discriminate. Qed.

Theorem receipt_reuse_does_not_skip_verification append_ok reuse strict_ok :
  select_evacuated_receipt append_ok reuse strict_ok false = false.
Proof. destruct append_ok, reuse, strict_ok; reflexivity. Qed.
