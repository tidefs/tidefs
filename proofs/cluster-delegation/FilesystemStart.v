(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool PeanoNat.
Require Import FilesystemBinding.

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
