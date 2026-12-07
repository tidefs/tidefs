(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool Lia.
Require Import Holder Reservations WriterWait CommittedPrefix.
Import ListNotations.
(* Scope the claim to one fixed domain and stable log. Process exit, sender CQ
   and cancellation do not project to Returned. An actual matching certified
   release in the committed suffix invalidates the premise. *)
Lemma row_survives_other_command b h g cmd : holds b h g -> cmd<>Returned h g ->
 holds (apply_command b cmd) h g.
Proof. intros H N. destruct cmd as [who m|who n|who n].
 - destruct H as (r & I & W & G). unfold apply_command,acquire; simpl.
   destruct (forallb _ _); exists r; simpl; tauto.
 - exact (hold_wait_step b h g 0 (MarkRow who n) H ltac:(simpl; tauto)).
 - apply (hold_wait_step b h g 0 (DropRow who n) H). intros [-> ->]. contradiction.
Qed.
Lemma surviving_row_refuses_write b who h g : holds b h g -> acquire b who Write=None.
Proof. intros (r & I & _). unfold acquire. destruct (forallb _ _) eqn:B; auto.
 apply forallb_forall with (x:=r) in B; auto. unfold pair_ok in B. simpl in B.
 now rewrite andb_false_r in B. Qed.
Lemma cut_never_retreats ops s n : well s -> n<=count s -> n<=count (fold_left persist ops s).
Proof. revert s; induction ops; simpl; auto. intros s W N. apply IHops; auto using well_persist.
 exact (proj1 (cut_step s n a W N)). Qed.
Definition recovered s := firstn (count s) (entries s).
Theorem cold_replay_needs_exact_release s ops h g who : well s ->
 holds (fold_left apply_command (recovered s) empty) h g ->
 let final:=fold_left persist ops s in
 ~In (Returned h g) (skipn (count s) (recovered final)) ->
 let b:=fold_left apply_command (recovered final) empty in
 holds b h g /\ acquire b who Write=None.
Proof. intros W H final N. pose proof (cut_never_retreats ops s (count s) W (Nat.le_refl _)) as C.
 assert (firstn (count s) (recovered final)=recovered s) as P.
 { unfold recovered. rewrite firstn_firstn,Nat.min_l by exact C. apply durable_prefix;auto. }
 rewrite <- (firstn_skipn (count s) (recovered final)),fold_left_app,P.
 remember (skipn (count s) (recovered final)) as suffix. clear Heqsuffix.
 remember (fold_left apply_command (recovered s) empty) as b. clear Heqb.
 assert (holds (fold_left apply_command suffix b) h g) as Keep.
 { revert b H; induction suffix; simpl; auto. intros b H. apply IHsuffix; [simpl in N;tauto|].
   apply row_survives_other_command;auto. simpl in N. intuition congruence. }
 split;auto. now apply (surviving_row_refuses_write _ who h g).
Qed.
