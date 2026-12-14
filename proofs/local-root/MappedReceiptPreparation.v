(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool List.
Require Import PreparedReceiptWitness.
Import ListNotations.

(* Natural numbers stand for exact, decoded identities and digest values.
   Ranges are half-open in physical member bytes, below the end label.
   The verified predecessor supplies occupied and reserved ranges; their
   construction and the I/O that produces readback are outside this model. *)
Definition interval := (nat * nat)%type.
Definition fits end_at r := (fst r <? snd r) && (snd r <=? end_at).
Definition apart (a b : interval) :=
  (snd a <=? fst b) || (snd b <=? fst a).
Fixpoint available end_at held writes :=
  match writes with
  | [] => true
  | r :: rest => fits end_at r && forallb (apart r) held &&
      available end_at (r :: held) rest
  end.

Record base := Base { member : nat; incarnation : nat; choice : nat }.
Definition same_base a b := (member a =? member b) &&
  (incarnation a =? incarnation b) && (choice a =? choice b).

Record route := Route { range : interval; serial : nat; digest : nat }.
Definition same_route a b := (fst (range a) =? fst (range b)) &&
  (snd (range a) =? snd (range b)) && (serial a =? serial b) &&
  (digest a =? digest b).
Fixpoint exact_routes expected readback :=
  match expected, readback with
  | [], [] => true
  | a :: xs, b :: ys => same_route a b && exact_routes xs ys
  | _, _ => false
  end.

(* The successor choice binds both the canonical receipt and the locator
   of the selected allocation view. Both must be among the exact routes. *)
Record handoff := Handoff { receipt : route; locator : route }.
Definition staged_routes h others := receipt h :: locator h :: others.
Definition sealed owner quoted end_at held h others readback flushed witness :=
  let writes := staged_routes h others in
  same_base owner quoted && available end_at held (map range writes) && flushed &&
  exact_routes writes readback && witness.

Lemma route_equality a b : same_route a b = true -> a = b.
Proof.
  destruct a as [[a0 a1] a2 a3], b as [[b0 b1] b2 b3].
  unfold same_route; cbn. repeat rewrite andb_true_iff.
  intros [[[A B] C] D]. apply Nat.eqb_eq in A, B, C, D. now subst.
Qed.

Lemma routes_equality a b : exact_routes a b = true -> a = b.
Proof.
  revert b. induction a as [|a xs IH]; intros [|b ys]; cbn; try discriminate; auto.
  intros H. apply andb_true_iff in H as [E R]. apply route_equality in E.
  apply IH in R. now subst.
Qed.

Lemma base_equality a b : same_base a b = true -> a = b.
Proof.
  destruct a, b. unfold same_base; cbn. repeat rewrite andb_true_iff.
  intros [[A B] C]. apply Nat.eqb_eq in A, B, C. now subst.
Qed.

Lemma available_avoids_held end_at held writes :
  available end_at held writes = true ->
  forall r old, In r writes -> In old held -> fits end_at r = true /\ apart r old = true.
Proof.
  revert held. induction writes as [|w rest IH]; intros held H r old I J; [contradiction|].
  cbn in H. apply andb_true_iff in H as [H Rest]. apply andb_true_iff in H as [F A].
  destruct I as [<-|I].
  - split; [exact F|]. now apply forallb_forall with (x := old) in A.
  - apply (IH (w :: held) Rest r old I). now right.
Qed.

Lemma available_disjoint_writes end_at held writes :
  available end_at held writes = true ->
  forall before r rest s after,
    writes = before ++ r :: rest ++ s :: after -> apart s r = true.
Proof.
  intros H before. revert writes held H.
  induction before as [|b before IH]; intros writes held H r rest s after E; subst writes; cbn in H.
  - apply andb_true_iff in H as [_ Tail].
    assert (I : In s (rest ++ s :: after)) by (apply in_or_app; right; now left).
    exact (proj2 (available_avoids_held _ _ _ Tail s r I (or_introl eq_refl))).
  - apply andb_true_iff in H as [_ Tail]. eapply IH; [exact Tail|reflexivity].
Qed.

Theorem prepare_binds_exact_current_routes owner quoted limit held h rest observed flush witness :
  sealed owner quoted limit held h rest observed flush witness = true ->
  owner = quoted /\ observed = staged_routes h rest /\ flush = true /\ witness = true /\
  forall r old, In r (map range (staged_routes h rest)) -> In old held ->
    fits limit r = true /\ apart r old = true.
Proof.
  unfold sealed. repeat rewrite andb_true_iff.
  intros [[[[Base Space] Flush] Routes] Witness].
  split; [now apply base_equality|]. split; [symmetry; now apply routes_equality|].
  split; [exact Flush|]. split; [exact Witness|]. now apply available_avoids_held.
Qed.

(* Final selector verification is shared, not reimplemented by this route.
   Neither an encoded witness nor readback before the prepare barrier can
   free a predecessor. The caller adopts the new in-memory view only when
   the ordinary publisher returns verified activation. *)
Definition may_install owner quoted limit held h rest observed prepare_sync prepare_witness
    select_sync normal_a normal_b witness :=
  may_ack (sealed owner quoted limit held h rest observed prepare_sync prepare_witness)
    select_sync normal_a normal_b witness.

Theorem install_requires_exact_prepare_and_ordinary_ack owner quoted limit held h rest observed
    p pw s a b w :
  may_install owner quoted limit held h rest observed p pw s a b w = true ->
  owner = quoted /\ observed = staged_routes h rest /\ p = true /\ pw = true /\
  s = true /\ a = true /\ b = true /\ w = true.
Proof.
  unfold may_install. intros H. apply ack_needs_the_new_witness_and_both_selectors in H
    as [P [S [A [B W]]]].
  apply prepare_binds_exact_current_routes in P as [C [R [F [V _]]]].
  tauto.
Qed.

Print Assumptions prepare_binds_exact_current_routes.
Print Assumptions available_disjoint_writes.
Print Assumptions install_requires_exact_prepare_and_ordinary_ack.
