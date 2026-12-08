(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Require Import RawReplayFrontier.
Import ListNotations.

(* The staged prefix includes both records of every new immutable dependency
   (payload and placement receipt). Existing dependencies must already have
   independent authority. The root/receipt pair is after the claimed prefix.
   Store observations authenticate the records; this model does not assume
   atomic appends or that a successful write persists before its barrier. *)
Definition claimed_frontier start (prefix : list record) := start + length prefix.

Theorem complete_prefix_excludes_both_selector_inputs start prefix root receipt :
  (forall i r, nth_error prefix i = Some r ->
       birth r = start + i /\ framed r = true) ->
  birth root = claimed_frontier start prefix ->
  birth receipt = S (birth root) ->
  framed root = true -> framed receipt = true ->
  recover start (prefix ++ [root; receipt]) = S (S (claimed_frontier start prefix)).
Proof.
  intros Prefix Root Receipt RootOk ReceiptOk.
  rewrite (ordered_framed_prefix_preserves_required_frontier _ _ _ Prefix).
  fold (claimed_frontier start prefix). simpl. unfold admits.
  rewrite Root, RootOk, Nat.eqb_refl.
  simpl. unfold admits. now rewrite Receipt, Root, ReceiptOk, Nat.eqb_refl.
Qed.

(* Equal-sized corruption of a payload or receipt is covered by the frame
   check; a stale frame from another lifetime fails the birth check. Neither
   permits the root to claim the omitted record, even if its own frame and
   the following receipt are readable. *)
Theorem bad_dependency_cannot_satisfy_bound start prefix bad rest root receipt :
  (forall i r, nth_error prefix i = Some r ->
       birth r = start + i /\ framed r = true) ->
  birth bad <> claimed_frontier start prefix \/ framed bad = false ->
  recover start (prefix ++ bad :: (rest ++ [root; receipt])) <
      claimed_frontier start (prefix ++ bad :: rest).
Proof.
  intros Prefix Bad. eapply torn_or_stale_record_cannot_meet_later_commit;
    [exact Prefix | exact Bad |].
  unfold claimed_frontier. rewrite app_length. simpl. lia.
Qed.

Inductive owner := NeedsReopen | MaySelect.
Record observations := {
  barrier : bool;
  dependency_payloads : bool;
  dependency_receipts : bool;
  exact_root : bool;
  exact_receipt_parent : bool;
  stopped : bool;
  prefix_end : nat;
}.

Definition finish wanted evidence :=
  if barrier evidence && dependency_payloads evidence &&
     dependency_receipts evidence && exact_root evidence &&
     exact_receipt_parent evidence && stopped evidence &&
     Nat.eqb (prefix_end evidence) wanted
  then MaySelect else NeedsReopen.

Theorem shared_prefix_selection_requires_exact_readbacks wanted evidence :
  finish wanted evidence = MaySelect ->
  barrier evidence = true /\ dependency_payloads evidence = true /\
  dependency_receipts evidence = true /\ exact_root evidence = true /\
  exact_receipt_parent evidence = true /\ stopped evidence = true /\
  prefix_end evidence = wanted.
Proof.
  unfold finish. destruct (_ && Nat.eqb _ _) eqn:E; [intro | discriminate].
  repeat rewrite andb_true_iff in E. rewrite Nat.eqb_eq in E. tauto.
Qed.

Theorem attempted_prefix_with_wrong_frontier_fences wanted evidence :
  prefix_end evidence <> wanted -> finish wanted evidence = NeedsReopen.
Proof. unfold finish. intros Bad. now rewrite (proj2 (Nat.eqb_neq _ _) Bad), andb_false_r. Qed.

Print Assumptions complete_prefix_excludes_both_selector_inputs.
Print Assumptions bad_dependency_cannot_satisfy_bound.
Print Assumptions shared_prefix_selection_requires_exact_readbacks.
Print Assumptions attempted_prefix_with_wrong_frontier_fences.
