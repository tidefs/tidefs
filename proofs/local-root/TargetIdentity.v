(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Sorting.Permutation.
Import ListNotations.

(* The caller has already checked each physical identity and pinned one
   roster revision. A key need only be unique in its resolution scope. *)
Section Roster.
Context {Member : Type}.
Variable key : Member -> nat.
Definition resolve (rows : list Member) k := find (fun m => key m =? k) rows.
Lemma round_trip rows m : NoDup (map key rows) -> In m rows ->
  resolve rows (key m) = Some m.
Proof.
  unfold resolve. induction rows as [|x xs IH]; simpl; [tauto|].
  intros U [E|I]; inversion U as [|? ? N V]; subst.
  - now rewrite Nat.eqb_refl.
  - destruct (key x =? key m) eqn:B; [|now apply IH].
    apply Nat.eqb_eq in B. exfalso. apply N. rewrite B. now apply in_map.
Qed.
Theorem ordered_targets rows perm chosen : NoDup (map key rows) ->
  Permutation rows perm -> incl chosen rows ->
  map (resolve perm) (map key chosen) = map Some chosen.
Proof.
  intros U P I. rewrite map_map. apply map_ext_in. intros m M.
  apply round_trip.
  - exact (Permutation_NoDup (Permutation_map key P) U).
  - exact (Permutation_in m P (I m M)).
Qed.

(* No first/last-match convention can recover every selected identity when
   two different members in the same scope have the same key. *)
Theorem resolver_exists rows : NoDup rows ->
  (NoDup (map key rows) <-> exists lookup : nat -> option Member,
    forall m, In m rows -> lookup (key m) = Some m).
Proof.
  intro U. split.
  - intro K. exists (resolve rows). intros m M. now apply round_trip.
  - intros [lookup H]. induction U as [|m rows N U IH]; simpl; constructor.
    + intro E. apply in_map_iff in E as [other [K O]].
      pose proof (H other (or_intror O)) as A. rewrite K, (H m (or_introl eq_refl)) in A.
      inversion A. subst. contradiction.
    + apply IH. intros x X. exact (H x (or_intror X)).
Qed.
(* Replacement can keep both the outgoing and incoming member addressable.
   [rows] is the complete durable roster, including an absent member. The
   exact slot check tells the caller which of the two GUIDs is not in it. *)
Definition admits_replacement rows other :=
  negb (existsb (fun m => key m =? key other) rows).

Theorem replacement_scope_unique rows other :
  NoDup (map key (other :: rows)) <->
  NoDup (map key rows) /\ admits_replacement rows other = true.
Proof.
  simpl map. unfold admits_replacement. rewrite negb_true_iff.
  assert (absent : existsb (fun m => key m =? key other) rows = false
                   <-> ~ In (key other) (map key rows)).
  { rewrite <- not_true_iff_false, existsb_exists. split.
    - intros N I. apply N. apply in_map_iff in I as [m [H M]].
      exists m. split; [exact M|now apply Nat.eqb_eq].
    - intros N [m [M H]]. apply N. apply in_map_iff.
      exists m. split; [now apply Nat.eqb_eq in H|exact M]. }
  rewrite absent. split.
  - intro U. inversion U; auto.
  - intros [U A]. now constructor.
Qed.
End Roster.

(* Fresh creation reserves all durable keys before looking at random draws.
   The draw list is bounded by the caller's attempt limit. *)
Definition fresh_key (used draws : list nat) :=
  find (fun k => negb (existsb (Nat.eqb k) used)) draws.

Theorem fresh_key_reserves used draws k :
  NoDup used -> fresh_key used draws = Some k -> NoDup (k :: used).
Proof.
  intros U F. unfold fresh_key in F. apply find_some in F as [_ F].
  apply negb_true_iff in F. constructor; [|exact U]. intro I.
  assert (E : existsb (Nat.eqb k) used = true).
  { apply existsb_exists. exists k. split; [exact I|apply Nat.eqb_refl]. }
  congruence.
Qed.

Theorem exhausted_draws_are_all_used used draws :
  fresh_key used draws = None -> forall k, In k draws -> In k used.
Proof.
  unfold fresh_key. intros F k I.
  pose proof (@find_none nat (fun x => negb (existsb (Nat.eqb x) used)) draws F k I) as E.
  apply negb_false_iff in E. apply existsb_exists in E as [other [I' K]].
  now apply Nat.eqb_eq in K; subst.
Qed.

(* For a strict cap of one, a domain key must not split a real domain.
   Reversing this implication also rules out false refusals from merging
   independent domains. Both maps are total on the admitted targets. *)
Section Domain.
Context {Member : Type}.
Variables compact actual : Member -> nat.
Theorem preserves_separation chosen :
  (forall x y, In x chosen -> In y chosen -> actual x = actual y -> compact x = compact y) ->
  NoDup (map compact chosen) -> NoDup (map actual chosen).
Proof.
  induction chosen as [|x xs IH]; simpl; intros F D; constructor; inversion D; subst.
  - intro E. apply in_map_iff in E as [y [Y I]].
    assert (K : compact y = compact x) by (apply F; auto).
    assert (In (compact x) (map compact xs)) by (rewrite <- K; now apply in_map).
    contradiction.
  - apply IH; auto.
Qed.
End Domain.

Theorem exact_partition {Member : Type} (compact actual : Member -> nat) chosen :
  (forall x y, In x chosen -> In y chosen ->
    (actual x = actual y <-> compact x = compact y)) ->
  (NoDup (map compact chosen) <-> NoDup (map actual chosen)).
Proof.
  intro E. split.
  - apply (@preserves_separation Member compact actual chosen).
    intros x y X Y H. now apply (proj1 (E x y X Y)).
  - apply (@preserves_separation Member actual compact chosen).
    intros x y X Y H. now apply (proj2 (E x y X Y)).
Qed.

(* Equal first halves, distinct full identities. One slot suffices for the
   ambiguity: there need not be duplicate keys inside the receipt itself. *)
Example two_resolutions :
  resolve fst [(7,1);(7,2)] 7 = Some (7,1) /\
  resolve fst [(7,2);(7,1)] 7 = Some (7,2).
Proof. split; reflexivity. Qed.
Example racks_are_not_sites :
  NoDup (map fst [(1,9);(2,9)]) /\ ~ NoDup (map snd [(1,9);(2,9)]).
Proof.
  simpl. split.
  - repeat constructor; simpl; intuition discriminate.
  - intro D. inversion D; subst. simpl in *. intuition.
Qed.

Print Assumptions ordered_targets.
Print Assumptions resolver_exists.
Print Assumptions replacement_scope_unique.
Print Assumptions fresh_key_reserves.
Print Assumptions exhausted_draws_are_all_used.
Print Assumptions preserves_separation.
Print Assumptions exact_partition.
