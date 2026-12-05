(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool Lia.
Require Import Holder.
Import ListNotations.

(* The adapter returns an affine token, not a wire-visible use ID. Each token
   has a fresh ghost ID and can be consumed only once and only on its holder.
   Forget/drop is a stutter. A CQE by itself is not a token completion. *)
Definition count h := match resident h with None => 0 | Some s => length (pins s) end.
Definition good_slot s := NoDup (pins s) /\ Forall (fun i => i <= high s) (pins s).
Definition good h := forall s, resident h = Some s -> good_slot s.
Lemma settled_good f o : (forall s, o = Some s -> good_slot s) -> good (settle f o).
Proof. unfold good; destruct o as [[t hi [|i rest]]|]; simpl; auto.
 intros H. destruct (serial t <=? f); simpl; [discriminate|auto]. Qed.
Lemma remove_subset i xs j : In j (remove Nat.eq_dec i xs) -> In j xs.
Proof. intros H. apply in_remove in H. tauto. Qed.
Lemma good_step h e : good h -> good (step h e).
Proof. intro H. destruct e as [t|r|r m i|r i]; simpl.
 - unfold offer. destruct (resident h); auto. destruct (_ <? _); auto.
   intros s [= <-]. split; constructor.
 - unfold recall. now apply settled_good.
 - destruct (begin_use _ _ _ _) as [n|] eqn:B; auto.
   apply begin_exact in B as (s & R & _ & _ & _ & F & ->).
   destruct (H s R) as (N & U). intros x [= <-]. split; simpl.
   + constructor; auto. intros I. apply (proj1 (Forall_forall _ _) U) in I. lia.
   + constructor; [lia|]. apply Forall_forall. intros j I. apply (proj1 (Forall_forall _ _) U) in I. lia.
 - unfold end_use. destruct (resident h) as [s|] eqn:R; auto. destruct (_ =? _); auto.
   apply settled_good. intros u [= <-]. destruct (H s R) as (N & U). split; simpl.
   + clear U. induction N; simpl; [constructor|]. destruct (Nat.eq_dec _ _); auto.
     constructor; [intro P; apply H0; eapply remove_subset; eauto|auto].
   + apply Forall_forall. intros j I. apply remove_subset in I; now apply (proj1 (Forall_forall _ _) U).
Qed.
Theorem reachable_good es : good (run es initial).
Proof. assert (forall h, good h -> good (run es h)) as H.
 { induction es; simpl; auto using good_step. } apply H. intros s; discriminate. Qed.
Lemma count_settle f t hi xs : count (settle f (Some (Slot t hi xs))) = length xs.
Proof. destruct xs; simpl; auto. destruct (serial t <=? f); reflexivity. Qed.
Theorem begin_count h serial m id n : begin_use h serial m id = Some n -> count n = S (count h).
Proof. intros B. apply begin_exact in B as (s & R & _ & _ & _ & _ & ->). unfold count; rewrite R; auto. Qed.
Lemma remove_one i xs : NoDup xs -> In i xs -> S (length (remove Nat.eq_dec i xs)) = length xs.
Proof. induction 1 as [|x xs N D IH]; simpl; [tauto|]. intros [E|I].
 - subst. destruct (Nat.eq_dec i i); [now rewrite notin_remove|congruence].
 - destruct (Nat.eq_dec i x); [congruence|]. simpl. now rewrite IH. Qed.
Theorem finish_count h g id : good h -> pinned h g id -> S (count (end_use h g id)) = count h.
Proof. intros H (s & R & E & I). unfold end_use. rewrite R, <- E, Nat.eqb_refl, count_settle.
 unfold count; rewrite R. apply remove_one; [now apply (H s R)|assumption]. Qed.

(* This is the sender's return decision for a matching nonzero recall, computed
   before settle discards a fully drained slot. A newer slot may stay pinned. *)
Definition ready h g := match resident h with
 | None => true | Some s => (g <? serial (ticket s)) || (count h =? 0) end.
Theorem ready_exact h g : 0 < g -> ready h g = can_return (recall h g) g.
Proof. intros G. unfold can_return, recall. rewrite settled_floor.
 assert ((0 <? g) = true) as P by (apply Nat.ltb_lt; lia).
 assert ((g <=? Nat.max g (stopped h)) = true) as M by (apply Nat.leb_le; lia).
 rewrite P,M. unfold ready,count. destruct (resident h) as [[t hi [|i rest]]|]; simpl; auto.
 - destruct (serial t <=? Nat.max g (stopped h)) eqn:L; simpl; [now rewrite orb_true_r|].
   apply Nat.leb_gt in L. assert ((g <? serial t) = true) as B by (apply Nat.ltb_lt; lia). now rewrite B.
 - now rewrite orb_false_r.
Qed.
