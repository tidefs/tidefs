(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool PeanoNat.
Require Import FilesystemBinding.
Require QueueRecall.

(* The recovered journal is exclusively held. The selected member is pinned
   until the voter stops. A reported replay failure cannot start a server. *)
Definition may_serve verified mode journal replayed :=
  open_voter verified mode journal && replayed.
Theorem serve_requires_exact_pair_and_replay verified mode journal replayed :
  may_serve verified mode journal replayed = true ->
  replayed = true /\ verified = true /\ (exists e, mode = Bound e /\ journal = Some e).
Proof.
  unfold may_serve. intros H. apply andb_true_iff in H as [pair ->].
  split; [reflexivity|now apply no_missing_or_wrong_journal in pair].
Qed.

(* The launcher attempts a diagnostic before entering the service loop.
   A failed sink returns OutputError instead of unwinding or waiting for
   a Linux pipe reader. Readiness still needs a fresh pair. *)
Definition voter_start verified mode journal replayed (output : QueueRecall.progress_result) :=
  match output with
  | QueueRecall.Printed | QueueRecall.OutputError => may_serve verified mode journal replayed
  end.

Theorem full_pipe_preserves_voter_start verified mode journal replayed staged :
  QueueRecall.pipe_progress staged false = QueueRecall.OutputError /\
  voter_start verified mode journal replayed (QueueRecall.pipe_progress staged false) =
  may_serve verified mode journal replayed.
Proof. destruct staged; split; reflexivity. Qed.

Theorem failed_output_does_not_authorize_voter verified mode journal replayed :
  voter_start verified mode journal replayed QueueRecall.OutputError = true ->
  replayed = true /\ verified = true /\ (exists e, mode = Bound e /\ journal = Some e).
Proof. apply serve_requires_exact_pair_and_replay. Qed.

Definition may_bootstrap explicit slot voted committed has_entries :=
  explicit && (slot =? 1) && negb voted && negb committed && negb has_entries.
Theorem bootstrap_is_explicit_and_pristine explicit slot voted committed has_entries :
  may_bootstrap explicit slot voted committed has_entries = true <->
  explicit = true /\ slot = 1 /\ voted = false /\ committed = false /\ has_entries = false.
Proof.
  unfold may_bootstrap. repeat rewrite andb_true_iff. rewrite Nat.eqb_eq.
  repeat rewrite negb_true_iff. tauto.
Qed.

(* The bound is checked under exclusive member custody, against the same
   enrollment and committed prefix. Replay does not waive that check. *)
Definition windowed_may_serve verified mode journal replayed window_checked :=
  may_serve verified mode journal replayed && window_checked.
Theorem windowed_serve_requires_seal_and_exact_replay verified mode journal replayed window_checked :
  windowed_may_serve verified mode journal replayed window_checked = true ->
  window_checked = true /\ replayed = true /\ verified = true /\
  exists e, mode = Bound e /\ journal = Some e.
Proof.
  unfold windowed_may_serve. intros H. apply andb_true_iff in H as [ready ->].
  split; [reflexivity|now apply serve_requires_exact_pair_and_replay in ready].
Qed.

(* The startup branch for a verified pending member checks exact replay
   and completion of the existing witnesses. Available append credit is not
   part of this test, so it admits a recovered root even at zero credit. *)
Definition repaired_may_serve verified mode journal replayed window_checked mirrored
  (_append_credit : nat) :=
  windowed_may_serve verified mode journal replayed window_checked && mirrored.

Theorem repair_after_replay_does_not_spend_credit
    verified mode journal replayed window_checked mirrored available :
  repaired_may_serve verified mode journal replayed window_checked mirrored available = true <->
  repaired_may_serve verified mode journal replayed window_checked mirrored 0 = true.
Proof. reflexivity. Qed.

Theorem repaired_service_needs_exact_replay_and_mirrors
    verified mode journal replayed window_checked mirrored available :
  repaired_may_serve verified mode journal replayed window_checked mirrored available = true ->
  mirrored = true /\ replayed = true /\ window_checked = true /\ verified = true.
Proof.
  unfold repaired_may_serve. intros H. apply andb_true_iff in H as [ready ->].
  apply windowed_serve_requires_seal_and_exact_replay in ready. tauto.
Qed.

(* Only a pending owner at the end of replay still holds the original
   selected cursor. A replayed mutation already took the conservative path. *)
Definition may_resume_window verified mode journal replayed pending nonempty
    append_only mirrored_before_repair matching_seals :=
  windowed_may_serve verified mode journal replayed matching_seals && pending &&
    nonempty && append_only && mirrored_before_repair.

Theorem resume_requires_complete_original_selection verified mode journal replayed
    pending nonempty append_only mirrored_before_repair matching_seals :
  may_resume_window verified mode journal replayed pending nonempty append_only
    mirrored_before_repair matching_seals = true ->
  pending = true /\ nonempty = true /\ append_only = true /\
  mirrored_before_repair = true /\ matching_seals = true /\ replayed = true /\
  verified = true /\ exists e, mode = Bound e /\ journal = Some e.
Proof.
  unfold may_resume_window. repeat rewrite andb_true_iff.
  intros [[[[ready ->] ->] ->] ->].
  apply windowed_serve_requires_seal_and_exact_replay in ready. tauto.
Qed.
