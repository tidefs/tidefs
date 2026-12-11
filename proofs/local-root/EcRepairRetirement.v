(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool List.
Import ListNotations.

(* Numeric member and birth stand for exact, non-reused physical identities,
   not a shard index, content digest, or placement receipt generation. *)
Definition physical_birth := (nat * nat)%type.
Definition same_birth (x y : physical_birth) :=
  (fst x =? fst y) && (snd x =? snd y).

Lemma same_birth_spec x y : same_birth x y = true <-> x = y.
Proof.
  destruct x as [mx bx], y as [my birth_y]. unfold same_birth; simpl.
  rewrite andb_true_iff, !Nat.eqb_eq. split.
  - intros [M B]. now subst my birth_y.
  - intro E. now inversion E.
Qed.

Record protection_view := {
  protection_revision : nat;
  selected_births : list physical_birth;
  retained_births : list physical_birth;
}.

Definition mentions (xs : list physical_birth) x := existsb (same_birth x) xs.

Lemma mentions_spec xs x : mentions xs x = true <-> In x xs.
Proof.
  unfold mentions. rewrite existsb_exists. split.
  - intros [y [Found Same]]. apply same_birth_spec in Same. now subst.
  - intro Found. exists x. split; [exact Found|now apply same_birth_spec].
Qed.

Definition protected (view : protection_view) x :=
  mentions (selected_births view) x || mentions (retained_births view) x.

Definition retirement_difference view (old : list physical_birth) :=
  filter (fun x => negb (protected view x)) old.

Theorem retirement_difference_exact view old x :
  In x (retirement_difference view old) <->
  In x old /\ ~ In x (selected_births view) /\ ~ In x (retained_births view).
Proof.
  unfold retirement_difference, protected.
  rewrite filter_In, negb_true_iff, orb_false_iff.
  split.
  - intros [Old [NoSelected NoRetained]]. repeat split; try assumption;
      intro InView; apply mentions_spec in InView; congruence.
  - intros [Old [NoSelected NoRetained]]. split; [exact Old|]. split;
      destruct (mentions _ _) eqn:Found; try reflexivity;
      apply mentions_spec in Found; contradiction.
Qed.

(* A supplied view is exact and complete for these candidate births and
   comes from a verified selection. None includes uncertain selection or
   incomplete coverage. The owner checks the protection revision at the
   queue decision; it must change when a relevant hold changes, even with
   the same selected receipt. Credit is for a whole batch of queue rows. *)
Definition quote_retirement revision credit old (observed : option protection_view) :=
  match observed with
  | None => None
  | Some view =>
      let rows := retirement_difference view old in
      if (revision =? protection_revision view) && (length rows <=? credit)
      then Some rows else None
  end.

Theorem retirement_quote_exact revision credit old observed rows :
  quote_retirement revision credit old observed = Some rows <->
  exists view, observed = Some view /\ revision = protection_revision view /\
    length rows <= credit /\ rows = retirement_difference view old.
Proof.
  destruct observed as [view|]; simpl.
  - destruct ((revision =? protection_revision view) &&
              (length (retirement_difference view old) <=? credit)) eqn:Ready.
    + apply andb_true_iff in Ready as [Fresh Fits]. apply Nat.eqb_eq in Fresh.
      apply Nat.leb_le in Fits. split.
      * intros E. inversion E; subst rows. now exists view.
      * intros [v [E [_ [_ Rows]]]]. inversion E; subst v. now rewrite Rows.
    + split; [discriminate|]. intros [v [E [Fresh [Fits Rows]]]].
      inversion E; subst v. rewrite Rows in Fits.
      apply Nat.eqb_eq in Fresh. apply Nat.leb_le in Fits.
      now rewrite Fresh, Fits in Ready.
  - split; [discriminate|]. now intros [view [E _]].
Qed.

Corollary retirement_quote_never_queues_protected revision credit old view rows x :
  quote_retirement revision credit old (Some view) = Some rows -> In x rows ->
  ~ In x (selected_births view) /\ ~ In x (retained_births view).
Proof.
  intros Quoted Queued. apply retirement_quote_exact in Quoted as [v [Eq [_ [_ Rows]]]].
  inversion Eq; subst v. subst rows. now apply retirement_difference_exact in Queued as [_ Safe].
Qed.

Theorem unique_old_births_produce_unique_queue_rows revision credit old observed rows :
  NoDup old -> quote_retirement revision credit old observed = Some rows -> NoDup rows.
Proof.
  intros Unique Quoted. apply retirement_quote_exact in Quoted as [v [_ [_ [_ ->]]]].
  unfold retirement_difference. now apply NoDup_filter.
Qed.

(* Eligible rows and births left under protection account for the complete
   old stripe. Releasing a retained view later needs its own fresh decision. *)
Theorem unqueued_old_birth_remains_protected revision credit old view rows x :
  quote_retirement revision credit old (Some view) = Some rows -> In x old ->
  ~ In x rows -> In x (selected_births view) \/ In x (retained_births view).
Proof.
  intros Quoted Old NotQueued.
  apply retirement_quote_exact in Quoted as [v [Eq [_ [_ Rows]]]].
  inversion Eq; subst v. subst rows.
  destruct (protected view x) eqn:Held.
  - unfold protected in Held. apply orb_true_iff in Held as [Selected|Retained];
      [left|right]; now apply mentions_spec.
  - exfalso. apply NotQueued. apply filter_In. split; [exact Old|now rewrite Held].
Qed.

Definition old_stripe : list physical_birth := [(1, 7); (2, 7); (3, 7)].
Definition repaired_stripe : list physical_birth := [(1, 7); (2, 7); (3, 8)].
Definition after_repair revision held :=
  {| protection_revision := revision; selected_births := repaired_stripe;
     retained_births := held |}.

Example identical_refill_queues_only_the_replaced_birth :
  quote_retirement 10 1 old_stripe (Some (after_repair 10 [])) = Some [(3, 7)].
Proof. reflexivity. Qed.

Example retained_predecessor_holds_the_replaced_birth :
  quote_retirement 10 1 old_stripe (Some (after_repair 10 [(3, 7)])) = Some [].
Proof. reflexivity. Qed.

Example old_view_cannot_ignore_a_new_hold_under_the_same_receipt :
  quote_retirement 11 1 old_stripe (Some (after_repair 10 [])) = None.
Proof. reflexivity. Qed.

Example too_little_queue_credit_refuses_instead_of_truncating :
  quote_retirement 10 0 old_stripe (Some (after_repair 10 [])) = None.
Proof. reflexivity. Qed.

Example unknown_view_is_not_a_proof_of_no_holds :
  quote_retirement 10 3 old_stripe None = None.
Proof. reflexivity. Qed.

Print Assumptions retirement_quote_never_queues_protected.
Print Assumptions unique_old_births_produce_unique_queue_rows.
Print Assumptions unqueued_old_birth_remains_protected.

(* The reconstructed bytes and the fresh post-barrier observation must
   separately match. A surviving receipt does not stand in for readback. *)
Definition refill_ack absent rebuilt_matches sealed written_birth observation :=
  match observation with
  | Some (observed_birth, body_matches) =>
      absent && rebuilt_matches && sealed && (written_birth =? observed_birth) && body_matches
  | None => false
  end.

Theorem refill_needs_the_exact_sealed_birth absent rebuilt_matches sealed written observation :
  refill_ack absent rebuilt_matches sealed written observation = true ->
  absent = true /\ rebuilt_matches = true /\ sealed = true /\
  observation = Some (written, true).
Proof.
  destruct observation as [[observed matches]|]; simpl; [|discriminate].
  rewrite !andb_true_iff, Nat.eqb_eq.
  intros [[[[A M] S] B] R]. now subst.
Qed.

Example verified_reconstruction_cannot_ack_a_damaged_readback :
  refill_ack true true true 9 (Some (9, false)) = false.
Proof. reflexivity. Qed.

Print Assumptions refill_needs_the_exact_sealed_birth.

(* Active raw replay uses framing to rebuild the index. It does not
   authenticate the body and integrity trailer before indexing a PUT. *)
Definition replayed_refill header footer (verified : bool) (birth : nat) :=
  if header && footer then Some (birth, verified) else None.

Theorem no_torn_refill_ack header footer verified birth :
  refill_ack true true true birth (replayed_refill header footer verified birth) = true ->
  header = true /\ footer = true /\ verified = true.
Proof.
  unfold replayed_refill.
  destruct header, footer, verified; simpl; try discriminate.
  all: rewrite Nat.eqb_refl; simpl; intuition discriminate.
Qed.

Print Assumptions no_torn_refill_ack.
