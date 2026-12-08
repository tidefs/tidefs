(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import List Arith Lia.
Import ListNotations.

(* Queue order is oldest first. An entry models one retained, charged
   copy. Reference bits never select bytes or substitute for validation. *)
Definition entry := (nat * bool)%type. (* weight, referenced *)
Definition weight (xs : list entry) := fold_right (fun x n => fst x + n) 0 xs.

Lemma rotate_weight : forall xs n, weight (xs ++ [(n, false)]) = n + weight xs.
Proof.
  induction xs as [|[a used] xs IH]; intros n; simpl in *; [lia|].
  change (a + weight (xs ++ [(n, false)]) = n + (a + weight xs)).
  rewrite IH. lia.
Qed.

(* Examine at most one revolution, then remove the head of the rotated
   queue. A referenced head moves to the back with its bit cleared. *)
Fixpoint victim (fuel : nat) (xs : list entry) : option (nat * list entry) :=
  match xs with
  | [] => None
  | (n, used) :: tail =>
    match fuel, used with
    | S fuel', true => victim fuel' (tail ++ [(n, false)])
    | _, _ => Some (n, tail)
    end
  end.

Theorem second_chance_preserves_other_charge : forall fuel xs n tail,
  victim fuel xs = Some (n, tail) -> weight xs = n + weight tail.
Proof.
  induction fuel as [|fuel IH]; intros [|[a used] xs] n tail H; simpl in H;
    try discriminate; try (inversion H; reflexivity).
  destruct used.
  - specialize (IH _ _ _ H). rewrite rotate_weight in IH. exact IH.
  - inversion H; reflexivity.
Qed.

Theorem referenced_head_yields_to_unreferenced_successor : forall a b xs,
  victim (S (S (length xs))) ((a, true) :: (b, false) :: xs) =
  Some (b, xs ++ [(a, false)]).
Proof. reflexivity. Qed.

Theorem nonempty_queue_can_evict : forall fuel x xs,
  exists n tail, victim fuel (x :: xs) = Some (n, tail).
Proof.
  induction fuel; intros [a used] xs; simpl.
  - eauto.
  - destruct used; [destruct xs; apply IHfuel | eauto].
Qed.

Print Assumptions second_chance_preserves_other_charge.
Print Assumptions referenced_head_yields_to_unreferenced_successor.
Print Assumptions nonempty_queue_can_evict.
