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

(* Replay loses the frontier at a torn frame or stale birth, even if both
   selector inputs are readable. The raw scanner does not authenticate put
   payloads to count births; exact payload and receipt readback are separate
   requirements below. *)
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

(* The two selector sync/readbacks remain ordered and independent. This
   only subsumes the final member sync of the enclosing Pool barrier. The
   Store observes other work and the Pool still validates its authority. *)
Inductive Completion := RefuseCompletion | FullPoolBarrier | CoveredMemberBarrier.

Definition complete_publication first second authority direct quiet : Completion :=
  if first && second && authority then
    if direct && quiet then CoveredMemberBarrier else FullPoolBarrier
  else RefuseCompletion.

Theorem coverage_requires_both_selectors_and_no_other_work first second authority direct quiet :
  complete_publication first second authority direct quiet = CoveredMemberBarrier ->
  first = true /\ second = true /\ authority = true /\ direct = true /\ quiet = true.
Proof. destruct first, second, authority, direct, quiet; simpl; intuition discriminate. Qed.

Theorem work_or_new_carrier_requires_full_barrier direct quiet :
  direct = false \/ quiet = false ->
  complete_publication true true true direct quiet = FullPoolBarrier.
Proof. destruct direct, quiet; simpl; intuition discriminate. Qed.

Theorem selection_or_authority_failure_refuses first second authority direct quiet :
  first = false \/ second = false \/ authority = false ->
  complete_publication first second authority direct quiet = RefuseCompletion.
Proof. destruct first, second, authority; simpl; intuition discriminate. Qed.

Print Assumptions coverage_requires_both_selectors_and_no_other_work.
Print Assumptions work_or_new_carrier_requires_full_barrier.
Print Assumptions selection_or_authority_failure_refuses.

(* The verified prefix read and selector preparation are in one exclusive
   owner turn. Exact location binds the member/window, record offset, key,
   birth and framing. At that location, a successful untransformed prefix
   observation returns the same committed bytes as a separate read; the
   model does not assert that a device stays healthy after observation. *)
Section PreparedRootReadback.
Context {Location Bytes : Type}.
Variable equal_location : Location -> Location -> bool.
Variable equal_bytes : Bytes -> Bytes -> bool.
Hypothesis locations_equal : forall a b, equal_location a b = true <-> a = b.
Hypothesis bytes_equal : forall a b, equal_bytes a b = true <-> a = b.

Definition exact_prepared_root verified read_checks current observed payload expected :=
  verified && equal_location current observed && equal_bytes payload expected && read_checks.

Theorem reused_prepared_root_matches_fresh_observation
    verified read_checks current observed payload expected (observe : Location -> Bytes) :
  observe observed = payload ->
  exact_prepared_root verified read_checks current observed payload expected = true ->
  observe current = expected /\ read_checks = true.
Proof.
  unfold exact_prepared_root. intros Read Exact.
  repeat rewrite andb_true_iff in Exact.
  destruct Exact as [[[Verified SameLocation] Payload] ReadChecks].
  apply locations_equal in SameLocation. apply bytes_equal in Payload. subst. auto.
Qed.

Theorem reused_prepared_root_refuses_wrong_location
    verified read_checks current observed payload expected :
  current <> observed ->
  exact_prepared_root verified read_checks current observed payload expected = false.
Proof.
  intro Wrong. unfold exact_prepared_root.
  destruct (equal_location current observed) eqn:E.
  - apply locations_equal in E. contradiction.
  - now repeat rewrite andb_false_r.
Qed.
End PreparedRootReadback.

Print Assumptions reused_prepared_root_matches_fresh_observation.
Print Assumptions reused_prepared_root_refuses_wrong_location.
