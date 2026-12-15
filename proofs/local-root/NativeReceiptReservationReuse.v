(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool.Bool Lia.

(* One checked, exclusively claimed member. The authenticated marker burns
   through [durable]. Only this live owner can consume that credit: reopening
   forgets its private cursor and skips every potentially exposed receipt.
   Refilling credit never selects a root. Rollover retains the marker. *)
Record custody := State {
  used : nat;
  durable : nat;
  live : bool;
}.
Definition open_at high := State high high true.
Definition fence st := State (used st) (durable st) false.
Definition rotate st : custody := st.
Definition refill st high verified :=
  if live st && verified then State (used st) (Nat.max high (durable st)) true
  else fence st.
Definition can_stage st first last :=
  live st = true /\ used st < first /\ first <= last /\ last <= durable st.

Inductive publish (st : custody) (first last : nat) : bool -> bool -> custody -> Prop :=
| Ack : can_stage st first last -> publish st first last true true (State last (durable st) true)
| PrepareFailed : can_stage st first last -> publish st first last false false (fence st)
| SelectFailed : can_stage st first last -> publish st first last true false (fence st).

Theorem confirmed_refill_never_rewinds st high : live st = true ->
  used (refill st high true) = used st /\ durable st <= durable (refill st high true).
Proof. unfold refill. intros ->. simpl. split; [reflexivity | apply Nat.le_max_r]. Qed.

Theorem failed_refill_cannot_stage st high first last :
  ~ can_stage (refill st high false) first last.
Proof. unfold can_stage, refill. destruct (live st); simpl; intuition discriminate. Qed.

Theorem within_credit_requires_no_new_refill st count max_value :
  live st = true -> 0 < count -> used st + count < max_value ->
  used st + count <= durable st -> can_stage st (S (used st)) (used st + count).
Proof. unfold can_stage. intros Hl Hn Hm Hd. repeat split; try assumption; lia. Qed.

Theorem selectors_require_both_publication_barriers st first last prepared selected out :
  publish st first last prepared selected out -> live out = true ->
  prepared = true /\ selected = true /\ used out = last /\ last <= durable out.
Proof. intros H. inversion H; subst; cbn; try discriminate. unfold can_stage in *. intuition. Qed.

Theorem next_success_has_disjoint_credit st a b next c d :
  publish st a b true true next -> can_stage (rotate next) c d -> b < c.
Proof. intros H. inversion H; subst. unfold rotate, can_stage. cbn. intuition. Qed.

Theorem reopen_never_reuses_potentially_exposed_generations st a b p s out c d :
  publish st a b p s out -> can_stage (open_at (durable out)) c d -> b < c.
Proof. intros H. inversion H; subst; unfold open_at, can_stage in *; cbn in *; lia. Qed.

Theorem exhausted_at_sentinel st max_value : max_value <= S (used st) ->
  ~ exists last, S (used st) <= last /\ last < max_value.
Proof. intros H [last [H1 H2]]. lia. Qed.

Print Assumptions confirmed_refill_never_rewinds.
Print Assumptions failed_refill_cannot_stage.
Print Assumptions within_credit_requires_no_new_refill.
Print Assumptions selectors_require_both_publication_barriers.
Print Assumptions next_success_has_disjoint_credit.
Print Assumptions reopen_never_reuses_potentially_exposed_generations.
Print Assumptions exhausted_at_sentinel.

(* The cold singleton publisher prices the ceiling marker together with
   the bounded root append and holds the exclusive owner through both.
   A refused quote has no effects; a verified refill does not select a
   root. [refill] abstracts the existing marker publication and readback. *)
Definition funded_refill st marker checkpoint outsiders available through verified :=
  if marker + checkpoint + outsiders <=? available
  then refill st through verified
  else st.

Theorem unpriced_cold_refill_keeps_owner st m c o a high verified :
  a < m + c + o -> funded_refill st m c o a high verified = st.
Proof.
  intro H. unfold funded_refill. now rewrite (proj2 (Nat.leb_gt _ _) H).
Qed.

Theorem cold_refill_funds_checkpoint_and_protects_outsiders st m c o a high n :
  live st = true -> used st = durable st -> 0 < n -> used st + n <= high ->
  m + c + o <= a ->
  can_stage (funded_refill st m c o a high true) (S (used st)) (used st + n)
  /\ m + c <= a - o.
Proof.
  intros Live Cold Count High Funded. unfold funded_refill.
  rewrite (proj2 (Nat.leb_le _ _) Funded). unfold refill. rewrite Live. simpl.
  unfold can_stage. simpl. pose proof (Nat.le_max_l high (durable st)).
  repeat split; try reflexivity; lia.
Qed.

Theorem failed_funded_cold_refill_stops_publication st m c o a high first last :
  m + c + o <= a ->
  ~ can_stage (funded_refill st m c o a high false) first last.
Proof.
  intro H. unfold funded_refill. rewrite (proj2 (Nat.leb_le _ _) H).
  apply failed_refill_cannot_stage.
Qed.

Print Assumptions unpriced_cold_refill_keeps_owner.
Print Assumptions cold_refill_funds_checkpoint_and_protects_outsiders.
Print Assumptions failed_funded_cold_refill_stops_publication.

(* Native VFS can re-enter admission under its existing member claim. The
   reused cursor is accepted only with the same verified frontier and exact
   selecting receipt generation. The durable ceiling is not rewound. A new
   claim starts at the durable ceiling even if it reads the same root. *)
Definition reenter st same_frontier selecting_generation : option custody :=
  if live st && same_frontier && (selecting_generation =? used st) &&
     (used st <=? durable st) then Some st else None.

Theorem reenter_keeps_exact_live_credit st same gen out :
  reenter st same gen = Some out ->
  same = true /\ live st = true /\ gen = used st /\ out = st.
Proof.
  unfold reenter. destruct (_ && _) eqn:E; [|discriminate].
  intro H. inversion H; subst out.
  repeat rewrite andb_true_iff in E. destruct E as [[[L S] G] _].
  apply Nat.eqb_eq in G. intuition.
Qed.

Theorem reentered_publish_does_not_refill_or_reuse st a b next n :
  publish st a b true true next -> 0 < n -> b + n <= durable next ->
  exists warm, reenter next true b = Some warm /\
               can_stage warm (S b) (b + n).
Proof.
  intros H Hn Bound. inversion H as [Can| |]; subst next; cbn in *.
  exists (State b (durable st) true). split.
  - assert (Fits : (b <=? durable st) = true) by (apply Nat.leb_le; lia).
    unfold reenter. cbn. now rewrite Nat.eqb_refl, Fits.
  - unfold can_stage. cbn. repeat split; try reflexivity; lia.
Qed.

Theorem reentry_does_not_carry_credit_across_a_cold_open st a b p s out c d :
  publish st a b p s out -> can_stage (open_at (durable out)) c d -> b < c.
Proof. exact (reopen_never_reuses_potentially_exposed_generations st a b p s out c d). Qed.

Print Assumptions reenter_keeps_exact_live_credit.
Print Assumptions reentered_publish_does_not_refill_or_reuse.
Print Assumptions reentry_does_not_carry_credit_across_a_cold_open.

(* FUSE startup may move the existing refill before ingress. Neither
   startup nor the reservation consumes a user receipt generation. *)
Definition prepaid_start st through barrier readback : option custody :=
  if live st && (durable st <? through) && barrier && readback
  then Some (State (used st) through true) else None.

Theorem prepaid_start_requires_verified_marker st through barrier readback next :
  prepaid_start st through barrier readback = Some next ->
  barrier = true /\ readback = true /\ used next = used st /\ durable next = through.
Proof.
  unfold prepaid_start. destruct (live st), (durable st <? through), barrier, readback;
    simpl; intro H; try discriminate; inversion H; auto.
Qed.

Theorem prepaid_restart_skips_prior_ceiling st through next a b :
  prepaid_start st through true true = Some next ->
  can_stage (open_at (durable next)) a b -> through < a.
Proof.
  intros H Stage. apply prepaid_start_requires_verified_marker in H as [_ [_ [_ Bound]]].
  unfold can_stage, open_at in Stage. simpl in Stage. rewrite Bound in Stage. lia.
Qed.

Print Assumptions prepaid_start_requires_verified_marker.
Print Assumptions prepaid_restart_skips_prior_ceiling.
