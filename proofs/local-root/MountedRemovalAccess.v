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
