(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import List.
Import ListNotations.

(* The read-only Pool owns the committed catalog. Authentication of its
   selected typed root and verification of retained roots/receipts are
   inputs to admission, not proved by this model. *)
Section ScheduledScrub.
Context {Dataset Root : Type}.
Variable committed : Dataset -> option Root.
Variable verify : Dataset -> Root -> bool.

Inductive effect := OpenReadOnlyPool | VerifyRoot (root : Root)
  | ScanContent (root : Root) | ReplayIntents | WriteMember.
Inductive outcome := Refused | Scanned (root : Root).

Definition scheduled_pass (dataset : Dataset) : outcome * list effect :=
  match committed dataset with
  | None => (Refused, [OpenReadOnlyPool])
  | Some root =>
      if verify dataset root
      then (Scanned root, [OpenReadOnlyPool; VerifyRoot root; ScanContent root])
      else (Refused, [OpenReadOnlyPool; VerifyRoot root])
  end.

Theorem scans_only_verified_selected_root : forall dataset root,
  fst (scheduled_pass dataset) = Scanned root ->
  committed dataset = Some root /\ verify dataset root = true.
Proof.
  intros dataset root H; unfold scheduled_pass in H.
  destruct (committed dataset) as [selected|] eqn:Hroot; [|discriminate].
  destruct (verify dataset selected) eqn:Hcheck; [|discriminate].
  inversion H; subst; auto.
Qed.

(* A raw slot cannot rescue a missing or invalid canonical selection. The
   rule is independent of whether the mounted dataset is the pool root. *)
Theorem refuses_missing_or_invalid_canonical_root : forall dataset,
  (committed dataset = None \/
   exists root, committed dataset = Some root /\ verify dataset root = false) ->
  fst (scheduled_pass dataset) = Refused.
Proof.
  intros dataset [H|[root [H Hv]]]; unfold scheduled_pass;
    rewrite H; [reflexivity|now rewrite Hv].
Qed.

Theorem content_scan_reuses_the_verified_root : forall dataset root,
  In (ScanContent root) (snd (scheduled_pass dataset)) ->
  snd (scheduled_pass dataset) = [OpenReadOnlyPool; VerifyRoot root; ScanContent root].
Proof.
  intros dataset root; unfold scheduled_pass.
  destruct (committed dataset) as [selected|]; [|simpl; intuition discriminate].
  destruct (verify dataset selected); simpl; intuition congruence.
Qed.

Theorem scrub_never_replays_or_writes : forall dataset,
  ~ In ReplayIntents (snd (scheduled_pass dataset)) /\
  ~ In WriteMember (snd (scheduled_pass dataset)).
Proof.
  intros dataset; unfold scheduled_pass.
  destruct (committed dataset) as [root|]; [destruct (verify dataset root)|];
    simpl; intuition discriminate.
Qed.
End ScheduledScrub.

Print Assumptions scans_only_verified_selected_root.
Print Assumptions refuses_missing_or_invalid_canonical_root.
Print Assumptions content_scan_reuses_the_verified_root.
Print Assumptions scrub_never_replays_or_writes.
