(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* One already validated, bounded allocation. Each internal node partitions
   its range exactly into its children. None forbids verifying the whole
   node as a unit. Prices are additive, one descriptor per chosen unit. *)
Inductive region := Block (p : option nat) | Split (p : option nat) (l r : region).
Definition price t := match t with Block p | Split p _ _ => p end.
Inductive plan : region -> nat -> nat -> Prop :=
  | whole t cost : price t = Some cost -> plan t 1 cost
  | parts p l r i j a b : plan l i a -> plan r j b -> plan (Split p l r) (i+j) (a+b).

Definition cheaper (x y : option nat) := match x,y with
  | Some a, Some b => Some (Nat.min a b)
  | None,_ => y | _,None => x end.
Definition add (x y : option nat) := match x,y with
  | Some a, Some b => Some (a+b) | _,_ => None end.
Definition single p (slots : nat) : option nat := match slots with 0 => None | _ => p end.

(* Specification recurrence. Implement bottom up with bounded rows, not
   recursive recomputation. Zero and impossible states cannot win a split. *)
Fixpoint best (t : region) (slots : nat) : option nat := match t with
  | Block p => single p slots
  | Split p l r => fold_right cheaper (single p slots)
      (map (fun i => add (best l i) (best r (slots-i))) (seq 0 (S slots)))
  end.
Definition within x (limit : nat) := exists c, x = Some c /\ c <= limit.
Lemma cheaper_ok x y n : within (cheaper x y) n <-> within x n \/ within y n.
Proof.
  destruct x as [a|], y as [b|]; unfold cheaper, within; simpl; try tauto.
  - split.
    + intros [c [E L]]. inversion E; subst. destruct (le_dec a b).
      * left. exists a; split; [auto|lia].
      * right. exists b; split; [auto|lia].
    + intros [[c [E L]]|[c [E L]]]; inversion E; subst; eexists; split; [reflexivity|lia|reflexivity|lia].
  - split; [tauto|intros [H|[c [E _]]]; [exact H|discriminate]].
  - split; [tauto|intros [[c [E _]]|H]; [discriminate|exact H]].
Qed.
Lemma candidates (f : nat -> option nat) xs initial n :
  within (fold_right cheaper initial (map f xs)) n <->
  within initial n \/ exists i, In i xs /\ within (f i) n.
Proof.
  induction xs as [|i xs IH]; simpl; [firstorder|]. rewrite cheaper_ok, IH. firstorder congruence.
Qed.
Lemma one p slots n : within (single p slots) n <->
  1 <= slots /\ exists c, p = Some c /\ c <= n.
Proof. destruct slots; simpl; unfold within; split; [intros [? [H _]]; discriminate|lia|auto with arith|tauto]. Qed.
Lemma both x y n : within (add x y) n <->
  exists a b, within x a /\ within y b /\ a+b <= n.
Proof.
  unfold within. split.
  - destruct x as [a|], y as [b|]; simpl; intros [c [E L]]; try discriminate.
    inversion E; subst. exists a,b. repeat split; eauto.
  - intros [a [b [[i [-> I]] [[j [-> J]] L]]]]. exists (i+j). simpl; split; [auto|lia].
Qed.

Theorem exact_budget t slots limit : within (best t slots) limit <->
  exists count cost, plan t count cost /\ count <= slots /\ cost <= limit.
Proof.
  revert slots limit. induction t as [p|p l L r R]; intros slots limit; cbn [best].
  - rewrite one. split.
    + intros [S [c [P N]]]. exists 1,c. split; [constructor; exact P|auto].
    + intros [k [c [P [S N]]]]. inversion P; subst. simpl in *. eauto.
  - rewrite candidates, one. split.
    + intros [[S [c [P N]]]|[i [I A]]].
      * exists 1,c. split; [constructor; exact P|auto].
      * apply in_seq in I. apply both in A as [a [b [X [Y N]]]].
        apply L in X as [j [x [PL [J U]]]]. apply R in Y as [k [y [PR [K V]]]].
        exists (j+k),(x+y). split; [now apply parts|lia].
    + intros [k [c [P [S N]]]]. inversion P; subst.
      * left. simpl in *. eauto.
      * right. exists i. split; [apply in_seq; lia|]. apply both.
        exists a,b. rewrite L,R. repeat split; [eexists; eexists; split; [eassumption|lia]
          |eexists; eexists; split; [eassumption|lia]|lia].
Qed.

Theorem least_cost t slots c : best t slots = Some c ->
  (exists k, plan t k c /\ k <= slots) /\
  (forall k x, plan t k x -> k <= slots -> c <= x).
Proof.
  intro B. assert (Min : forall k x, plan t k x -> k <= slots -> c <= x).
  { intros k x P K. assert (within (best t slots) x) as W by
        (apply exact_budget; exists k,x; auto).
    destruct W as [y [E N]]. congruence. }
  split; [|exact Min].
  destruct (proj1 (exact_budget t slots c) (ex_intro _ c (conj B (Nat.le_refl c))))
    as [k [x [P [K N]]]]. specialize (Min k x P K).
  replace c with x by lia. eauto.
Qed.

(* Four blocks, one full read and eight additional first-block reads.
   Charge 1 per unit visited plus 1 per covered block in that unit. *)
Definition pair p a b := Split (Some p) (Block (Some a)) (Block (Some b)).
Definition hot_left := Split (Some 45) (pair 27 18 2) (pair 3 2 2).
Example variable_grain : map (best hot_left) [0;1;2;3;4] =
  [None;Some 45;Some 30;Some 23;Some 23].
Proof. reflexivity. Qed.
Example stream : best (Split (Some 5) (pair 3 2 2) (pair 3 2 2)) 4 = Some 5.
Proof. reflexivity. Qed.
Example no_cheaper_partial_authentication :
  best (Split (Some 45) (Block None) (Block (Some 2))) 2 = Some 45.
Proof. reflexivity. Qed.

Print Assumptions exact_budget.
Print Assumptions least_cost.
