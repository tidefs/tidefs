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

(* The four slots hold groups, not individual whole-file requests.
   Group identity includes the generation, length and copy type.
   A window is a singleton with an exact inode and page. *)
Record refusal := Refusal { failed : window; partial : bool }.
Definition group_key r :=
  let w := failed r in
  (version w, span w, if partial r then (ino w, Some (page w)) else (ino w / 32, None)).
Definition slot_bit i := i mod 32.
Definition member base mask i := (base =? i / 32) && Nat.testbit mask (slot_bit i).
Theorem refusal_bit_fits i : slot_bit i < 32.
Proof. apply Nat.mod_upper_bound. lia. Qed.
Theorem refusal_identity_exact a b :
  group_key a = group_key b -> slot_bit (ino (failed a)) = slot_bit (ino (failed b)) ->
  ino (failed a) = ino (failed b) /\ version (failed a) = version (failed b) /\
  span (failed a) = span (failed b) /\ partial a = partial b /\
  (partial a = true -> page (failed a) = page (failed b)).
Proof.
  destruct a as [x []], b as [y []]; unfold group_key, slot_bit; cbn [partial failed];
    intros Key Bit; inversion Key; subst; try discriminate.
  - intuition congruence.
  - assert (ino x / 32 = ino y / 32) by assumption.
    pose proof (Nat.div_mod (ino x) 32 ltac:(lia)).
    pose proof (Nat.div_mod (ino y) 32 ltac:(lia)). repeat split; try discriminate; lia.
Qed.
Theorem refusal_exact_update base mask i j : base = i / 32 ->
  member base (Nat.setbit mask (slot_bit i)) j = ((i =? j) || member base mask j) /\
  member base (Nat.clearbit mask (slot_bit i)) j = (negb (i =? j) && member base mask j).
Proof.
  intros ->. unfold member, slot_bit. destruct (Nat.eqb_spec i j) as [-> | Different].
  - now rewrite Nat.eqb_refl, Nat.setbit_eq, Nat.clearbit_eq.
  - destruct (i / 32 =? j / 32) eqn:E; [|now split].
    apply Nat.eqb_eq in E.
    assert (i mod 32 <> j mod 32).
    { pose proof (Nat.div_mod i 32 ltac:(lia)).
      pose proof (Nat.div_mod j 32 ltac:(lia)). lia. }
    rewrite Nat.setbit_neq, Nat.clearbit_neq by congruence. now split.
Qed.

(* The adapter removes an inode from its old group before recording a
   new range. Interpret each group by the requests its live bits name. *)
Definition forget (key : nat) (prior : list refusal) :=
  filter (fun r => negb (ino (failed r) =? key)) prior.
Theorem invalidation_forgets_refusal key r prior :
  ino (failed r) = key -> ~ In r (forget key prior).
Proof.
  intros Same Hit. apply filter_In in Hit. rewrite Same, Nat.eqb_refl in Hit.
  intuition discriminate.
Qed.
Theorem repeat_requires_latest_refusal a b prior :
  ino (failed a) = ino (failed b) -> In a (b :: forget (ino (failed b)) prior) -> a = b.
Proof.
  intros Same [Now | Past]; [now symmetry|].
  exfalso. now apply (invalidation_forgets_refusal _ a prior Same).
Qed.
Definition promote (group : list refusal) (remaining : list (list refusal)) :=
  group :: firstn 3 remaining.
Theorem four_groups_bound group remaining : length (promote group remaining) <= 4.
Proof. unfold promote. rewrite length_cons, length_firstn. lia. Qed.
Theorem another_member_preserves_first a b group remaining :
  ino (failed a) <> ino (failed b) -> In a group ->
  In a (concat (promote (b :: forget (ino (failed b)) group) remaining)).
Proof.
  intros Different Present. simpl. right. apply in_or_app. left. apply filter_In.
  split; [assumption|]. now rewrite (proj2 (Nat.eqb_neq _ _) Different).
Qed.
Print Assumptions refusal_bit_fits.
Print Assumptions refusal_identity_exact.
Print Assumptions refusal_exact_update.
Print Assumptions four_groups_bound.
Print Assumptions another_member_preserves_first.
Print Assumptions invalidation_forgets_refusal.
Print Assumptions repeat_requires_latest_refusal.

(* The repeat promoted its group. A funded file consumes its own bit.
   No older group contributes hints. Windows are singletons. *)
Definition after_fill (sibling : bool) (r : refusal) (front : list refusal) :=
  if sibling && negb (partial r) then forget (ino (failed r)) front else nil.

Theorem grant_retains_only_neighbors sibling r front candidate :
  In candidate (after_fill sibling r front) <->
  sibling = true /\ partial r = false /\ In candidate front /\
  ino (failed candidate) <> ino (failed r).
Proof.
  unfold after_fill. destruct sibling, (partial r); simpl; try intuition discriminate.
  unfold forget. rewrite filter_In, negb_true_iff, Nat.eqb_neq. intuition.
Qed.

Theorem grant_reduces_pending r front :
  In r front -> length (after_fill true r front) < length front.
Proof.
  intro Present. unfold after_fill. destruct (partial r).
  - destruct front; [contradiction | simpl; lia].
  - simpl. unfold forget. induction front as [|a rest IH]; [contradiction |].
    simpl. destruct (ino (failed a) =? ino (failed r)) eqn:Same.
    + simpl. apply Nat.lt_succ_r. apply filter_length_le.
    + simpl. apply (proj1 (Nat.succ_lt_mono _ _)). apply IH. destruct Present as [Equal|Later].
      * subst a. now rewrite Nat.eqb_refl in Same.
      * assumption.
Qed.
Print Assumptions grant_retains_only_neighbors.
Print Assumptions grant_reduces_pending.

(* One requesting mount, after ordinary admission denied net growth.
   No repeated hint means no exchange attempt. A busy or absent registry
   and a failed search all give None. The donor accounts separately. *)
Record pressure := Pressure {
  deferred : nat; retries_failed : nat; grants : nat; grant_bytes : nat
}.
Definition pressure_event (repeated : bool) (result : option charges) growth :=
  if repeated then
    match result with
    | Some _ => Pressure 0 0 1 growth
    | None => Pressure 0 1 0 0
    end
  else Pressure 1 0 0 0.
Definition add_pressure cap a b := Pressure
  (Nat.min cap (deferred a + deferred b))
  (Nat.min cap (retries_failed a + retries_failed b))
  (Nat.min cap (grants a + grants b))
  (Nat.min cap (grant_bytes a + grant_bytes b)).

Theorem one_pressure_outcome repeated result growth :
  let p := pressure_event repeated result growth in
  deferred p + retries_failed p + grants p = 1.
Proof. now destruct repeated, result. Qed.
Theorem refused_pressure_has_no_credit repeated growth :
  let p := pressure_event repeated None growth in
  deferred p + retries_failed p = 1 /\ grant_bytes p = 0.
Proof. destruct repeated; now split. Qed.
Theorem reported_transfer_is_recipient_growth c growth victim limit repeated cold c' :
  exchange c growth victim limit repeated cold = Some c' ->
  let p := pressure_event repeated (Some c') growth in
  grants p = 1 /\ grant_bytes p = requester c' - requester c /\ grant_bytes p <= victim.
Proof.
  intro H. pose proof (one_donor_preserves_limits _ _ _ _ _ _ _ H) as Bounds.
  assert (Repeat : repeated = true) by tauto. subst repeated.
  simpl. unfold used in Bounds. lia.
Qed.
Theorem pressure_sum_saturates cap a b :
  let p := add_pressure cap a b in
  deferred p <= cap /\ retries_failed p <= cap /\ grants p <= cap /\ grant_bytes p <= cap.
Proof. simpl. lia. Qed.
Print Assumptions one_pressure_outcome.
Print Assumptions refused_pressure_has_no_credit.
Print Assumptions reported_transfer_is_recipient_growth.
Print Assumptions pressure_sum_saturates.
