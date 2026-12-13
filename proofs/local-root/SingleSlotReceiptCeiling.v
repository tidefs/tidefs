(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith List Lia Permutation.

Section SingleSlot.
  Context {receipt physical_key object_key : Type}.
  Variable location : receipt -> physical_key.
  Variable object : receipt -> object_key.
  Variable bound_key : object_key -> physical_key.
  Variable generation : receipt -> nat.

  (* Each row has passed the same strict record read and receipt decoder.
     Key binding is deterministic, not assumed collision-free. The raw
     index visits each selected physical key once, with no sibling slot. *)
  Definition single_slot (rows : list receipt) := NoDup (map location rows).
  Definition correctly_bound (rows : list receipt) :=
    Forall (fun r => location r = bound_key (object r)) rows.

  Lemma unique_mapped_pair {A B : Type} (f : A -> B) rows x y :
    NoDup (map f rows) -> In x rows -> In y rows -> f x = f y -> x = y.
  Proof.
    induction rows as [|a rest IH]; simpl; [tauto|].
    intros Unique X Y Eq; inversion Unique as [| ? ? Absent Tail]; subst.
    destruct X as [<-|X], Y as [<-|Y]; [reflexivity| | |].
    - exfalso; apply Absent; rewrite Eq; now apply in_map.
    - exfalso; apply Absent; rewrite <- Eq; now apply in_map.
    - now apply IH.
  Qed.

  Lemma repeated_generation_must_be_conflicting first second rest :
    single_slot (first :: second :: rest) ->
    generation first = generation second -> first <> second.
  Proof.
    unfold single_slot; simpl. intros Unique _ E.
    inversion Unique as [| ? ? Absent Tail]; subst.
    apply Absent. now left.
  Qed.

  Theorem distinct_single_slot_rows_cannot_claim_one_object rows x y :
    single_slot rows -> correctly_bound rows ->
    In x rows -> In y rows -> object x = object y -> x = y.
  Proof.
    unfold single_slot, correctly_bound. rewrite Forall_forall.
    intros Unique Bound X Y Eq.
    apply (unique_mapped_pair location rows x y Unique X Y).
    rewrite (Bound _ X), (Bound _ Y), Eq. reflexivity.
  Qed.

  (* After import validates inventory, an exact slot probe observes either
     no row or the sole row at the subject's bound key. An unrelated receipt
     at that key is not a successor, even if its generation is higher. *)
  Lemma deletion_successor_from_one_slot rows subject prior candidate :
    correctly_bound rows ->
    (forall r, In r rows /\ location r = bound_key subject <-> candidate = Some r) ->
    forall r,
      (In r rows /\ object r = subject /\ prior < generation r) <->
      (candidate = Some r /\ object r = subject /\ prior < generation r).
  Proof.
    intros Bound Slot r. unfold correctly_bound in Bound.
    rewrite Forall_forall in Bound. split.
    - intros (Present & Subject & Newer). repeat split; try assumption.
      apply Slot. split; [exact Present|]. now rewrite (Bound _ Present), Subject.
    - intros (Found & Subject & Newer). apply Slot in Found. tauto.
  Qed.

  Definition full_generation_consistency rows :=
    forall a b, In a rows -> In b rows -> generation a = generation b -> a = b.

  Lemma distinct_rows rows : single_slot rows -> NoDup rows.
  Proof.
    unfold single_slot. induction rows as [|a rest IH]; simpl; [constructor|].
    intro H. inversion H as [| ? ? Absent Tail]; subst. constructor.
    - intro Present. apply Absent. now apply in_map.
    - now apply IH.
  Qed.

  Lemma distinct_check rows :
    NoDup rows -> NoDup (map generation rows) <-> full_generation_consistency rows.
  Proof.
    intros Unique; split.
    - intros NoRepeat a b A B Same.
      exact (unique_mapped_pair generation rows a b NoRepeat A B Same).
    - induction rows as [|a rest IH]; [constructor|].
      intros Check. simpl in *. inversion Unique as [| ? ? Absent Tail]; subst.
      constructor.
      + intros Seen. apply in_map_iff in Seen as [b [Same InTail]].
        assert (b = a) by (apply Check; [now right|now left|exact Same]).
        subst b. now apply Absent.
      + apply IH; [exact Tail|]. unfold full_generation_consistency in *.
        intros x y X Y. apply Check; now right.
  Qed.
  Theorem generation_set_preserves_full_check rows :
    single_slot rows -> NoDup (map generation rows) <-> full_generation_consistency rows.
  Proof. intros Unique. now apply distinct_check, distinct_rows. Qed.

  (* For the ceiling check only, discard an identical second copy. The
     matching slot is sufficient for comparison, but matching keys alone
     are not evidence of full receipt equality. *)
  Section Mirror.
    Variable equal : forall x y : receipt, {x = y} + {x <> y}.
    Variables (first : list receipt) (at_key : physical_key -> option receipt).
    Hypothesis lookup : forall k r,
      at_key k = Some r <-> In r first /\ location r = k.

    Definition keep_second r :=
      match at_key (location r) with
      | None => true
      | Some a => if equal a r then false else true
      end.

    Lemma keep_exact r : keep_second r = true <-> ~ In r first.
    Proof.
      assert (E : at_key (location r) = Some r <-> In r first).
      { rewrite lookup. tauto. }
      unfold keep_second. rewrite <- E. destruct (at_key (location r)) as [a|].
      - destruct (equal a r); subst; split; intros; congruence.
      - split; intros; congruence.
    Qed.

    Definition representatives second := first ++ filter keep_second second.

    Lemma same_membership second r :
      In r (representatives second) <-> In r (first ++ second).
    Proof.
      unfold representatives. rewrite !in_app_iff, filter_In, keep_exact.
      destruct (in_dec equal r first); tauto.
    Qed.

    Lemma distinct_representatives second :
      single_slot first -> single_slot second -> NoDup (representatives second).
    Proof.
      intros A B. unfold representatives.
      pose proof (distinct_rows first A) as Unique.
      pose proof (NoDup_filter keep_second (distinct_rows second B)) as Tail.
      assert (Disjoint : forall x, In x first -> ~ In x (filter keep_second second)).
      { intros x H. rewrite filter_In, keep_exact. tauto. }
      clear lookup A. induction Unique as [|x xs Absent Rest IH]; simpl; auto.
      constructor.
      - rewrite in_app_iff. specialize (Disjoint x (or_introl eq_refl)). tauto.
      - apply IH. intros y Y. apply Disjoint. now right.
    Qed.

    (* Second may be any prefix. Thus a generation conflict becomes visible
       at the same second-member position, not at a new sort position. *)
    Theorem compact_mirror_ceiling second :
      single_slot first -> single_slot second ->
      (NoDup (map generation (representatives second)) <->
       full_generation_consistency (first ++ second)).
    Proof.
      intros A B. rewrite distinct_check by now apply distinct_representatives.
      unfold full_generation_consistency. split; intros H x y X Y.
      - apply H; now apply same_membership.
      - apply H; now apply same_membership.
    Qed.
  End Mirror.
End SingleSlot.

Print Assumptions deletion_successor_from_one_slot.
Print Assumptions compact_mirror_ceiling.

(* Representatives arrive in physical key order, not original member
   order. Each carries (generation, original rank). At every rank cut,
   check the same prefix the member-ordered reader would have seen. *)
Module ConflictRank.
Definition through cut := flat_map (fun row : nat * nat =>
  if snd row <=? cut then cons (fst row) nil else nil).
Definition reached cut (v : option nat) :=
  match v with Some r => r <= cut | None => False end.
Definition earlier (x y : option nat) :=
  match x, y with
  | Some a, Some b => Some (Nat.min a b)
  | None, _ => y
  | _, None => x
  end.

Record summary := { least : nat -> option nat; conflict : option nat }.
Definition empty := {| least := fun _ => None; conflict := None |}.
Definition add g rank s :=
  let old := least s g in
  {| least := fun k => if k =? g then earlier (Some rank) old else least s k;
     conflict := earlier (conflict s) (option_map (Nat.max rank) old) |}.
Fixpoint scan rows :=
  match rows with
  | nil => empty
  | (g,r) :: tail => add g r (scan tail)
  end.

Lemma earlier_spec c a b :
  reached c (earlier a b) <-> reached c a \/ reached c b.
Proof. destruct a,b; simpl; try tauto; lia. Qed.
Lemma pair_spec c r a :
  reached c (option_map (Nat.max r) a) <-> r <= c /\ reached c a.
Proof. destruct a; simpl; [lia|tauto]. Qed.

Theorem first_conflict rows c :
  (forall g, reached c (least (scan rows) g) <-> In g (through c rows)) /\
  (~ reached c (conflict (scan rows)) <-> NoDup (through c rows)).
Proof.
  induction rows as [|[g r] tail [Seen Clean]].
  - simpl. split; [tauto|]. split; [intros; constructor|tauto].
  - unfold through in *. cbn [scan flat_map snd fst add least conflict]. split.
    + intro k. destruct (Nat.eq_dec k g) as [->|Ne].
      * rewrite Nat.eqb_refl, earlier_spec, Seen. simpl.
        destruct (r <=? c) eqn:E; [apply Nat.leb_le in E|apply Nat.leb_gt in E];
          simpl; intuition lia.
      * rewrite (proj2 (Nat.eqb_neq k g) Ne), Seen.
        destruct (r <=? c); simpl; intuition congruence.
    + rewrite earlier_spec, pair_spec, Seen. destruct (r <=? c) eqn:E.
      * apply Nat.leb_le in E. simpl. rewrite NoDup_cons_iff. tauto.
      * apply Nat.leb_gt in E. simpl. intuition lia.
Qed.

(* If a generation does not fit, compact the table to one row per
   occupied slot, retaining the best conflict separately. Sorting these
   rows together with the unconsumed input preserves every rank cut. *)
Lemma same_tail (xs ys zs : list nat) :
  (forall g, In g ys <-> In g zs) -> NoDup zs ->
  (NoDup (xs ++ ys) <-> NoDup ys /\ NoDup (xs ++ zs)).
Proof.
  intros Same Unique. induction xs as [|x xs IH]; simpl; [tauto|].
  rewrite !NoDup_cons_iff, !in_app_iff, Same, IH. tauto.
Qed.

Theorem switch_to_sort done kept rest sorted c :
  (forall g, reached c (least (scan done) g) <-> In g (through c kept)) ->
  NoDup (through c kept) -> Permutation (rest ++ kept) sorted ->
  (NoDup (through c (rest ++ done)) <->
     ~ reached c (conflict (scan done)) /\ NoDup (through c sorted)).
Proof.
  intros Keep Unique Order. destruct (first_conflict done c) as [Seen Clean].
  rewrite Clean. unfold through in *. rewrite <- Order, !flat_map_app.
  apply same_tail; [intro g; now rewrite <- Seen, Keep|exact Unique].
Qed.

Example later_member_seen_first :
  conflict (add 4 5 (add 4 2 (add 4 9 empty))) = Some 5.
Proof. reflexivity. Qed.
End ConflictRank.

Print Assumptions ConflictRank.first_conflict.
Print Assumptions ConflictRank.switch_to_sort.
