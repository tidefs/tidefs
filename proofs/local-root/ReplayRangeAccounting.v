From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

Inductive Kind := Hole | Unwritten | Data.
Definition counted (k : Kind) := match k with Data => 1 | _ => 0 end.
Definition reserved (k : Kind) := match k with Unwritten => 1 | _ => 0 end.
Definition overlay (selected : nat -> bool) (old : nat -> Kind) (i : nat) :=
  if selected i then Data else old i.
Fixpoint measure (weight : Kind -> nat) (count : nat) (file : nat -> Kind) :=
  match count with O => 0 | S n => weight (file n) + measure weight n file end.

Lemma range_data_growth : forall n old selected,
  measure counted n (overlay selected old) = measure counted n old +
  measure (fun k => match k with Data => 0 | _ => 1 end) n
    (fun i => if selected i then old i else Data).
Proof.
  induction n; intros; simpl; auto.
  rewrite IHn. unfold overlay at 1. destruct (selected n), (old n); simpl; lia.
Qed.

Lemma range_reservation_conversion : forall n old selected,
  measure reserved n old = measure reserved n (overlay selected old) +
  measure reserved n (fun i => if selected i then old i else Data).
Proof.
  induction n; intros; simpl; auto.
  pose proof (IHn old selected). unfold overlay at 1.
  destruct (selected n), (old n); simpl; lia.
Qed.

Lemma overlapping_writes_count_once : forall old a b i,
  overlay b (overlay a old) i = overlay (fun j => a j || b j) old i.
Proof. intros. unfold overlay. destruct (a i), (b i); reflexivity. Qed.

Print Assumptions range_data_growth.
Print Assumptions range_reservation_conversion.
Print Assumptions overlapping_writes_count_once.
