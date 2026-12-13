(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* The caller supplies authenticated closures and terminal custody evidence.
   These obligations do not establish that a parser, disk, or provider meets
   those premises. Allocation remains disabled during repair, so no complete
   census of rejected choices is needed to write the fixed selector copies. *)
Record authority := Authority {
  epoch : nat;
  copies_converged : bool;
  selected_verified : bool;
  old_provider_fenced : bool
}.
Definition may_issue current prior_epoch :=
  copies_converged current && selected_verified current &&
  old_provider_fenced current && (prior_epoch <? epoch current).

Theorem issue_requires_new_epoch_and_repaired_copies state prior_epoch :
  may_issue state prior_epoch = true ->
  copies_converged state = true /\ selected_verified state = true /\
  old_provider_fenced state = true /\ prior_epoch < epoch state.
Proof. unfold may_issue. rewrite !andb_true_iff, Nat.ltb_lt. intuition. Qed.

Section Arena.
  Variable selected retained pins custody : list nat.
  Definition cold_unavailable := selected ++ retained ++ pins ++ custody.
  Definition live_unavailable (deferred : list nat) := cold_unavailable ++ deferred.
  Definition is_free blocked slot := negb (existsb (Nat.eqb slot) blocked).

  Lemma is_free_iff blocked slot : is_free blocked slot = true <-> ~ In slot blocked.
  Proof.
    unfold is_free. rewrite negb_true_iff. split.
    - intros H I. assert (existsb (Nat.eqb slot) blocked = true) as E.
      { apply existsb_exists. exists slot. now rewrite Nat.eqb_refl. }
      congruence.
    - intros H. destruct (existsb (Nat.eqb slot) blocked) eqn:E; [|reflexivity].
      apply existsb_exists in E as [other [I Q]]. apply Nat.eqb_eq in Q. subst other.
      contradiction.
  Qed.

  Theorem deferred_release_does_not_make_retained_slots_free deferred slot :
    In slot retained -> is_free (live_unavailable deferred) slot = false.
  Proof.
    intros I. destruct (is_free _ _) eqn:E; [|reflexivity].
    apply is_free_iff in E. exfalso. apply E.
    unfold live_unavailable, cold_unavailable. repeat rewrite in_app_iff. auto.
  Qed.

  Theorem cold_may_recover_abandoned_work_only_outside_live_closure deferred slot :
    is_free (cold_unavailable ++ deferred) slot = false ->
    is_free cold_unavailable slot = true -> In slot deferred.
  Proof.
    intros Blocked Free. apply is_free_iff in Free.
    unfold is_free in Blocked. apply negb_false_iff in Blocked.
    apply existsb_exists in Blocked as [other [I Q]]. apply Nat.eqb_eq in Q. subst other.
    apply in_app_iff in I. tauto.
  Qed.
End Arena.

(* An exact birth is the pair (epoch, allocation sequence), not the slot. *)
Theorem earlier_epoch_cannot_match_new_allocation (old new seq_old seq_new : nat) :
  old < new -> (old, seq_old) <> (new, seq_new).
Proof. intros Order Equal. inversion Equal. lia. Qed.

(* Selection and verification are separate: an unreadable winner is not
   evidence that the earlier publication should be served instead. *)
Definition recover (chosen : option nat) (verified : bool) : option nat :=
  match chosen with
  | Some root => if verified then Some root else None
  | None => None
  end.

Theorem unverified_winner_cannot_fall_back winner :
  recover (Some winner) false = None.
Proof. reflexivity. Qed.

Definition grants_fit current pending incoming limit :=
  current + pending + incoming <=? limit.

Theorem selecting_one_grant_preserves_retirement_limit current pending incoming actual limit :
  grants_fit current pending incoming limit = true -> actual <= incoming ->
  current + actual + pending <= limit.
Proof. unfold grants_fit. rewrite Nat.leb_le. lia. Qed.

Print Assumptions issue_requires_new_epoch_and_repaired_copies.
Print Assumptions deferred_release_does_not_make_retained_slots_free.
Print Assumptions cold_may_recover_abandoned_work_only_outside_live_closure.
Print Assumptions earlier_epoch_cannot_match_new_allocation.
Print Assumptions unverified_winner_cannot_fall_back.
Print Assumptions selecting_one_grant_preserves_retirement_limit.
