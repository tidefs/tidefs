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

(* Whole files and windows use separate bitmaps. Window identities
   include the exact page, including page zero. *)
Record refusal := Refusal { failed : window; partial : bool }.
Definition group_key r :=
  let w := failed r in
  (version w, span w, ino w / 32, if partial r then Some (page w) else None).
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
    intros Key Bit; inversion Key; subst; try discriminate;
    assert (ino x / 32 = ino y / 32) by assumption;
    pose proof (Nat.div_mod (ino x) 32 ltac:(lia));
    pose proof (Nat.div_mod (ino y) 32 ltac:(lia)); repeat split; try discriminate; lia.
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

(* Equal generation and length are group fields. The per-inode cells
   hold exact positive first pages. Zero clears one inode. *)
Definition page_update (cells : nat -> nat) i start j :=
  if (i / 11 =? j / 11) && (i mod 11 =? j mod 11) then start else cells j.
Theorem page_update_exact cells i start j :
  page_update cells i start j = if i =? j then start else cells j.
Proof.
  unfold page_update. destruct (Nat.eqb_spec i j) as [-> | Different].
  - now rewrite !Nat.eqb_refl.
  - destruct (_ && _) eqn:E; [|reflexivity].
    apply andb_true_iff in E as [Block Slot]. apply Nat.eqb_eq in Block.
    apply Nat.eqb_eq in Slot. pose proof (Nat.div_mod i 11 ltac:(lia)).
    pose proof (Nat.div_mod j 11 ltac:(lia)). lia.
Qed.
Definition page_lookup v bytes (cells : nat -> nat) k :=
  let p := cells k in
  if (0 <? p) && (p <=? 255) then Some (Refusal (Window k v p bytes) true) else None.
Theorem page_pair_exact v bytes i j a b k :
  i <> j -> 0 < a <= 255 -> 0 < b <= 255 ->
  let pair := page_update (page_update (fun _ => 0) i a) j b in
  page_lookup v bytes pair k =
    if i =? k then Some (Refusal (Window i v a bytes) true)
    else if j =? k then Some (Refusal (Window j v b bytes) true) else None.
Proof.
  intros Other [A B] [C D]. unfold page_lookup. cbv zeta. rewrite !page_update_exact.
  destruct (Nat.eqb_spec i k), (Nat.eqb_spec j k); try congruence; subst;
    rewrite ?(proj2 (Nat.ltb_lt _ _) A), ?(proj2 (Nat.leb_le _ _) B),
            ?(proj2 (Nat.ltb_lt _ _) C), ?(proj2 (Nat.leb_le _ _) D); reflexivity.
Qed.
Theorem page_clear_exact v bytes cells i k :
  page_lookup v bytes (page_update cells i 0) k =
    if i =? k then None else page_lookup v bytes cells k.
Proof. unfold page_lookup. rewrite page_update_exact. now destruct (i =? k). Qed.
Print Assumptions page_update_exact.
Print Assumptions page_pair_exact.
Print Assumptions page_clear_exact.

(* A mixed group holds fifteen separate lengths for one generation.
   A cell is absent (zero) or a positive count of whole 512-byte units. *)
Definition size_code bytes :=
  if (bytes mod 512 =? 0) && (bytes / 512 <=? 255) then bytes / 512 else 0.
Definition size_update (cells : nat -> nat) i code j :=
  if (i / 15 =? j / 15) && (i mod 15 =? j mod 15) then code else cells j.
Theorem size_code_exact bytes : size_code bytes <> 0 ->
  size_code bytes <= 255 /\ 512 * size_code bytes = bytes.
Proof.
  unfold size_code. destruct (_ && _) eqn:E; [|contradiction].
  apply andb_true_iff in E as [Aligned Fits]. apply Nat.eqb_eq in Aligned.
  apply Nat.leb_le in Fits. pose proof (Nat.div_mod bytes 512 ltac:(lia)). lia.
Qed.
Theorem size_update_exact cells i code j :
  size_update cells i code j = if i =? j then code else cells j.
Proof.
  unfold size_update. destruct (Nat.eqb_spec i j) as [-> | Different].
  - now rewrite !Nat.eqb_refl.
  - destruct (_ && _) eqn:E; [|reflexivity].
    apply andb_true_iff in E as [Block Slot]. apply Nat.eqb_eq in Block.
    apply Nat.eqb_eq in Slot. pose proof (Nat.div_mod i 15 ltac:(lia)).
    pose proof (Nat.div_mod j 15 ltac:(lia)). lia.
Qed.
Theorem mixed_conversion_exact i j a b k :
  i <> j -> size_code a <> 0 -> size_code b <> 0 ->
  let pair := size_update (size_update (fun _ => 0) i (size_code a)) j (size_code b) in
  512 * pair k = if i =? k then a else if j =? k then b else 0.
Proof.
  intros Other A B. cbv zeta. rewrite !size_update_exact.
  apply size_code_exact in A. apply size_code_exact in B.
  destruct (Nat.eqb_spec i k), (Nat.eqb_spec j k); intuition congruence.
Qed.
Print Assumptions size_code_exact.
Print Assumptions size_update_exact.
Print Assumptions mixed_conversion_exact.

(* The adapter removes an inode from its old group before recording a
   new range. Interpret each group by the requests its live bits or cells name. *)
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

(* Interpret pending as the live members across all four groups. Each
   inode appears at most once. A grant consumes that inode, including
   for a window. An ordinary local fill ends the pressure history. *)
Definition after_fill (sibling : bool) (r : refusal) (pending : list refusal) :=
  if sibling then forget (ino (failed r)) pending else nil.

Theorem grant_keeps_independent_refusals sibling r pending candidate :
  In candidate (after_fill sibling r pending) <->
  sibling = true /\ In candidate pending /\ ino (failed candidate) <> ino (failed r).
Proof.
  unfold after_fill. destruct sibling; [|simpl; intuition discriminate].
  unfold forget. rewrite filter_In, negb_true_iff, Nat.eqb_neq. intuition.
Qed.

Theorem two_grants_preserve_other_requests a b pending candidate :
  In candidate (after_fill true b (after_fill true a pending)) <->
  In candidate pending /\ ino (failed candidate) <> ino (failed a) /\
  ino (failed candidate) <> ino (failed b).
Proof. rewrite !grant_keeps_independent_refusals. intuition. Qed.

Theorem grant_reduces_pending r pending :
  In r pending -> length (after_fill true r pending) < length pending.
Proof.
  intro Present. unfold after_fill, forget. induction pending as [|a rest IH]; [contradiction |].
  simpl. destruct (ino (failed a) =? ino (failed r)) eqn:Same.
  - simpl. apply Nat.lt_succ_r. apply filter_length_le.
  - simpl. apply (proj1 (Nat.succ_lt_mono _ _)). apply IH. destruct Present as [Equal|Later].
    + subst a. now rewrite Nat.eqb_refl in Same.
    + assumption.
Qed.
Print Assumptions grant_keeps_independent_refusals.
Print Assumptions two_grants_preserve_other_requests.
Print Assumptions grant_reduces_pending.

(* Count decoded live members, not refusal events. A page-zero window
   remains partial. No member contributes to both categories. *)
Definition refused_files (rs : list refusal) :=
  length (filter (fun r => negb (partial r)) rs).
Definition refused_windows (rs : list refusal) := length (filter partial rs).
Theorem refusal_counts_partition rs :
  refused_files rs + refused_windows rs = length rs.
Proof.
  unfold refused_files, refused_windows. induction rs as [|r rest IH]; [reflexivity|].
  simpl. destruct (partial r); simpl; lia.
Qed.
Theorem refusal_counts_combine a b :
  refused_files (a ++ b) = refused_files a + refused_files b /\
  refused_windows (a ++ b) = refused_windows a + refused_windows b.
Proof. unfold refused_files, refused_windows. now rewrite !filter_app, !length_app. Qed.
Theorem grant_lowers_refusal_counts r pending :
  In r pending -> let next := after_fill true r pending in
  refused_files next + refused_windows next < refused_files pending + refused_windows pending.
Proof. intro Present. cbv zeta. rewrite !refusal_counts_partition. now apply grant_reduces_pending. Qed.

(* A fresh group needs a slot after removing any superseded request.
   Promotion keeps the first three remaining groups. Only the members
   beyond them contribute to capacity losses. *)
Definition lost_requests (remaining : list (list refusal)) :=
  length (concat (skipn 3 remaining)).
Theorem promotion_accounts_for_every_member group remaining :
  length (concat (promote group remaining)) + lost_requests remaining =
  length group + length (concat remaining).
Proof.
  unfold promote, lost_requests. rewrite concat_cons, length_app, <- Nat.add_assoc.
  rewrite <- length_app, <- concat_app, firstn_skipn. reflexivity.
Qed.
Theorem room_preserves_refusals remaining :
  length remaining <= 3 -> lost_requests remaining = 0.
Proof. intro H. unfold lost_requests. rewrite skipn_all2 by assumption. reflexivity. Qed.
Theorem full_table_counts_oldest a b c oldest :
  lost_requests (a :: b :: c :: oldest :: nil) = refused_files oldest + refused_windows oldest.
Proof. rewrite refusal_counts_partition. unfold lost_requests. simpl. now rewrite app_nil_r. Qed.
Theorem loss_counter_composes cap prior a b :
  Nat.min cap (Nat.min cap (prior + lost_requests a) + lost_requests b) =
  Nat.min cap (prior + lost_requests a + lost_requests b).
Proof. lia. Qed.
Print Assumptions promotion_accounts_for_every_member.
Print Assumptions room_preserves_refusals.
Print Assumptions full_table_counts_oldest.
Print Assumptions loss_counter_composes.

(* Split a live history by membership in the same charge snapshot used
   for the primary dataset rows, independent of the sampled byte count. *)
Definition without_charge (keys : list nat) (active : list nat) :=
  filter (fun k => negb (existsb (Nat.eqb k) keys)) active.
Theorem uncharged_history_exact keys active k :
  In k (without_charge keys active) <-> In k active /\ ~ In k keys.
Proof.
  unfold without_charge. rewrite filter_In, negb_true_iff, <- not_true_iff_false, existsb_exists.
  split.
  - intros [Live No]. split; [assumption|]. intro Charged. apply No.
    exists k. split; [assumption|apply Nat.eqb_refl].
  - intros [Live No]. split; [assumption|]. intros [j [Charged Same]].
    apply Nat.eqb_eq in Same. subst j. contradiction.
Qed.
Print Assumptions refusal_counts_partition.
Print Assumptions refusal_counts_combine.
Print Assumptions grant_lowers_refusal_counts.
Print Assumptions uncharged_history_exact.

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

(* The added section contains only activity from a live dataset that
   neither of the existing sections represents. It carries no charge. *)
Definition uncharged_activity (keys history active : list nat) :=
  without_charge (keys ++ history) active.

Theorem uncharged_activity_is_live_and_not_duplicated keys history active k :
  In k (uncharged_activity keys history active) <->
    In k active /\ ~ In k keys /\ ~ In k history.
Proof.
  unfold uncharged_activity. rewrite uncharged_history_exact, in_app_iff. tauto.
Qed.

Print Assumptions uncharged_activity_is_live_and_not_duplicated.
