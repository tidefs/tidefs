(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia List.

(* One verified refill has already accounted for any local replacement.
   A single cold sibling entry must cover the entire remaining growth.
   The exchange transfers funded bytes before releasing any surplus.
   Other includes all other partitions' data, not free bytes. *)
Record charges := Charges { requester : nat; donor : nat; other : nat }.
Definition used c := requester c + donor c + other c.
Definition exchange c growth victim limit repeated cold :=
  if repeated && cold && (growth <=? victim) &&
     (requester c + growth <=? limit) &&
     (victim + requester c + growth <=? donor c)
  then Some (Charges (requester c + growth) (donor c - victim) (other c))
  else None.

Theorem one_donor_preserves_limits c growth victim limit repeated cold c' :
  exchange c growth victim limit repeated cold = Some c' ->
  used c' <= used c /\ requester c' <= limit /\
  requester c' <= donor c' /\ other c' = other c /\
  donor c' + victim = donor c /\ requester c' = requester c + growth /\
  repeated = true /\ cold = true.
Proof.
  unfold exchange. destruct (_ && _) eqn:H; [|discriminate].
  repeat rewrite andb_true_iff in H. repeat rewrite Nat.leb_le in H.
  intro E; inversion E; subst. unfold used; simpl. intuition lia.
Qed.

Theorem transferred_credit_stays_funded c growth victim limit repeated cold c' :
  exchange c growth victim limit repeated cold = Some c' ->
  used (Charges (requester c + growth) (donor c - growth) (other c)) = used c /\
  used c' + (victim - growth) = used c.
Proof.
  unfold exchange. destruct (_ && _) eqn:H; [|discriminate].
  repeat rewrite andb_true_iff in H. repeat rewrite Nat.leb_le in H.
  intro E; inversion E; subst. unfold used; simpl. lia.
Qed.

Print Assumptions one_donor_preserves_limits.
Print Assumptions transferred_credit_stays_funded.

(* The adapter compares the last refusal for this inode with the request before
   consulting the owner. A window is not a whole file, even at page zero. *)
Record window := Window { ino : nat; version : nat; page : nat; span : nat }.
Definition same_window left right :=
  (ino left =? ino right) && (version left =? version right) &&
  (page left =? page right) && (span left =? span right).
Definition fund_window c growth victim limit previous request cold :=
  if victim <=? 2 * growth
  then exchange c growth victim limit (same_window previous request) cold
  else None.

Theorem only_same_refused_window_reclaims c growth victim limit previous request cold c' :
  fund_window c growth victim limit previous request cold = Some c' ->
  previous = request /\ cold = true /\ growth <= victim /\ victim <= 2 * growth /\
  requester c' <= donor c' /\ used c' <= used c /\ other c' = other c.
Proof.
  unfold fund_window. destruct (_ <=? _) eqn:bound; [|discriminate].
  apply Nat.leb_le in bound. intro Admit.
  pose proof (one_donor_preserves_limits _ _ _ _ _ _ _ Admit) as Limits.
  assert (Same : same_window previous request = true) by tauto.
  assert (Equal : previous = request).
  { destruct previous, request. unfold same_window in Same. simpl in Same.
    repeat rewrite andb_true_iff in Same. repeat rewrite Nat.eqb_eq in Same.
    intuition congruence. }
  unfold used in *. intuition lia.
Qed.
Print Assumptions only_same_refused_window_reclaims.

(* Whole files and windows have distinct identities, including page zero.
   Success and cache clear reset the history; invalidation removes one key. *)
Record refusal := Refusal { failed : window; partial : bool }.
Definition forget (key : nat) (prior : list refusal) :=
  filter (fun r => negb (ino (failed r) =? key)) prior.
Definition remember r prior :=
  r :: firstn 3 (forget (ino (failed r)) prior).

Theorem four_refusals_bound r prior : length (remember r prior) <= 4.
Proof. unfold remember. rewrite length_cons, length_firstn. lia. Qed.

Theorem another_refusal_preserves_first a b prior :
  ino (failed a) <> ino (failed b) -> In a (remember b (remember a prior)).
Proof.
  intro Other. apply Nat.eqb_neq in Other. right.
  unfold remember, forget. simpl. rewrite Other. now left.
Qed.

Theorem invalidation_forgets_refusal key r prior :
  ino (failed r) = key -> ~ In r (forget key prior).
Proof.
  intros Same Hit. apply filter_In in Hit. rewrite Same, Nat.eqb_refl in Hit.
  intuition discriminate.
Qed.

Theorem repeat_requires_latest_refusal a b prior :
  ino (failed a) = ino (failed b) -> In a (remember b prior) -> a = b.
Proof.
  intros Same [Now | Past]; [now symmetry|].
  exfalso. apply (invalidation_forgets_refusal _ a prior Same).
  rewrite <- (firstn_skipn 3 (forget (ino (failed b)) prior)).
  apply in_or_app. now left.
Qed.
Print Assumptions four_refusals_bound.
Print Assumptions another_refusal_preserves_first.
Print Assumptions invalidation_forgets_refusal.
Print Assumptions repeat_requires_latest_refusal.
