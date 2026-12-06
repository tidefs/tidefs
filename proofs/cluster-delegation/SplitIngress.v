(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Lia.
Import ListNotations.
(* Counts represent workers retained by two independent accept loops, not TCP
   backlog entries. Reap only removes a worker from its own listener. *)
Inductive lane := Ordinary | ReturnLane.
Inductive event := Accept | Reap.
Record slots := Slots { ordinary : nat; returns : nat }.
Definition change cap e n := match e with
 | Accept => if n <? cap then S n else n
 | Reap => Nat.pred n end.
Definition step (limit s:slots) (evt:lane*event) := match evt with
 | (Ordinary,e) => Slots (change (ordinary limit) e (ordinary s)) (returns s)
 | (ReturnLane,e) => Slots (ordinary s) (change (returns limit) e (returns s)) end.
Definition within s limit := ordinary s<=ordinary limit /\ returns s<=returns limit.
Definition run limit es s := fold_left (step limit) es s.
Definition can_take_return limit s := returns s <? returns limit.
Lemma count_stays_bounded c e n : n<=c -> change c e n<=c.
Proof. intro H. destruct e; simpl; [destruct (Nat.ltb_spec n c)|]; lia. Qed.
Lemma one_step_bounded limit s e : within s limit -> within (step limit s e) limit.
Proof. destruct e as [[] e]; intros [D R]; split; simpl; auto using count_stays_bounded. Qed.
Theorem split_ingress_bounded limit es s : within s limit -> within (run limit es s) limit.
Proof. revert s. induction es as [|e es IH]; simpl; auto using one_step_bounded. Qed.
Theorem ordinary_trace_keeps_return_slots limit es s :
 returns (run limit (map (fun e=>(Ordinary,e)) es) s)=returns s.
Proof. unfold run. revert s. induction es as [|e es IH]; intros s.
 - reflexivity.
 - simpl. rewrite IH. reflexivity. Qed.
Theorem return_admission_under_ordinary_load limit es s : returns s<returns limit ->
 can_take_return limit (run limit (map (fun e=>(Ordinary,e)) es) s)=true.
Proof. unfold can_take_return. rewrite ordinary_trace_keeps_return_slots. intro H. now apply Nat.ltb_lt. Qed.
Theorem full_return_cannot_borrow_ordinary limit s : returns s=returns limit ->
 step limit s (ReturnLane,Accept)=s.
Proof. destruct s as [d r], limit as [cd cr]. simpl. intro H. subst cr. unfold change.
 now rewrite Nat.ltb_irrefl. Qed.
