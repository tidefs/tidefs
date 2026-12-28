(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Bool Arith Lia.

(* The source is not inferred from the Pool name. Coupled publication
   needs a checked selected filesystem, a matching queue and no side
   effects. A split or suffix publication still has different authority. *)
Definition allowed (source selected queue : nat) (typed single catalog tail : bool) :=
  (source =? selected) && (queue =? source) && typed && single && negb catalog && negb tail.
Theorem exact_cut s p q t r c x : allowed s p q t r c x = true ->
  p = s /\ q = s /\ t = true /\ r = true /\ c = false /\ x = false.
Proof. unfold allowed. rewrite !andb_true_iff, !Nat.eqb_eq, !negb_true_iff. intuition congruence. Qed.
Theorem renamed_ordinary_cut id : allowed id id id true true false false = true.
Proof. unfold allowed. rewrite Nat.eqb_refl. reflexivity. Qed.
Theorem cannot_borrow_queue s p q t r c x : q <> s -> allowed s p q t r c x = false.
Proof. intros. destruct (allowed s p q t r c x) eqn:E; auto.
  apply exact_cut in E. tauto. Qed.
Theorem guarded_remains_guarded s p q t r c : allowed s p q t r c true = false.
Proof. unfold allowed. simpl. rewrite andb_false_r. reflexivity. Qed.

Definition acknowledge source mounted expected installed (posted covered : bool) :=
  (source =? mounted) && (expected =? installed) && posted && covered.
Theorem projected_ack_is_exact source mounted expected installed posted covered :
  acknowledge source mounted expected installed posted covered = true ->
  source = mounted /\ expected = installed /\ posted = true /\ covered = true.
Proof. unfold acknowledge. rewrite !andb_true_iff, !Nat.eqb_eq. intuition. Qed.

Print Assumptions exact_cut.
Print Assumptions renamed_ordinary_cut.
Print Assumptions cannot_borrow_queue.
Print Assumptions guarded_remains_guarded.
Print Assumptions projected_ack_is_exact.
