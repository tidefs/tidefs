(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List.
Import ListNotations.

(* One admitted attempt. Its ticket binds the owner, reserved range, exact
   parent and successor bytes. The executor supplies verified completions;
   this model does not authenticate bytes or model the medium. The entire
   dependency seal is one phase here, not one submission. *)
Inductive step := DependencySeal | PrepareWrite | PrepareBarrier | VerifyPreparedPair
  | VerifyPriorSelectors | WitnessWrite | FirstWrite | FirstBarrier | FirstReadback
  | WitnessReadback | SecondWrite | SecondBarrier | VerifyAllSelectors | VerifySelectedReceipt
  | FinalSeal.

Definition order := [DependencySeal; PrepareWrite; PrepareBarrier; VerifyPreparedPair;
  VerifyPriorSelectors; WitnessWrite; FirstWrite; FirstBarrier; FirstReadback;
  WitnessReadback; SecondWrite; SecondBarrier; VerifyAllSelectors; VerifySelectedReceipt; FinalSeal].

Definition step_eq (a b : step) : {a = b} + {a <> b}.
Proof. decide equality. Defined.

Inductive state := Refused | Waiting (done : list step) (issued : step)
  | Ready (done : list step) | Uncertain | Acknowledged.

(* Waiting retains custody through cancellation until terminal collection.
   No second submission is possible from Waiting. Uncertain needs recovery,
   not a fresh attempt. Refused is only a pre-admission result. *)
Definition start admitted := if admitted : bool then Ready [] else Refused.

Definition issue s :=
  match s with
  | Ready done =>
      match nth_error order (length done) with
      | Some op => Waiting done op
      | None => s
      end
  | _ => s
  end.

Definition collect s (same_ticket : bool) (op : step) (verified : bool) :=
  match s with
  | Waiting done expected =>
      if same_ticket then
        if step_eq op expected then
          if verified then Ready (done ++ [op]) else Uncertain
        else s
      else s
  | _ => s
  end.

Definition ack (still_current : bool) s :=
  match s with
  | Ready done =>
      if list_eq_dec step_eq done order then
        if still_current then Acknowledged else Uncertain
      else s
  | _ => s
  end.

Theorem refusal_cannot_issue : issue (start false) = Refused.
Proof. reflexivity. Qed.

Theorem waiting_retains_custody done op other ok :
  issue (Waiting done op) = Waiting done op /\
  collect (Waiting done op) false other ok = Waiting done op.
Proof. split; reflexivity. Qed.

Theorem wrong_step_cannot_advance done expected other ok :
  other <> expected ->
  collect (Waiting done expected) true other ok = Waiting done expected.
Proof. intro H. simpl. destruct (step_eq other expected); congruence. Qed.

Theorem terminal_failure_is_not_refusal done op :
  collect (Waiting done op) true op false = Uncertain /\
  issue Uncertain = Uncertain /\
  (forall current, ack current Uncertain = Uncertain).
Proof. simpl. destruct (step_eq op op); intuition. Qed.

Theorem acknowledgment_requires_complete_order current s :
  s <> Acknowledged -> ack current s = Acknowledged ->
  s = Ready order /\ current = true.
Proof.
  destruct s; simpl; try congruence.
  destruct (list_eq_dec step_eq done order); destruct current; intuition congruence.
Qed.

Definition succeed s :=
  match issue s with
  | Waiting done op => collect (Waiting done op) true op true
  | x => x
  end.

Example no_ack_after_first_copy_readback :
  let state := Nat.iter 9 succeed (start true) in
  ack true state = Ready [DependencySeal; PrepareWrite; PrepareBarrier; VerifyPreparedPair;
                     VerifyPriorSelectors; WitnessWrite; FirstWrite; FirstBarrier; FirstReadback].
Proof. reflexivity. Qed.

Example second_copy_cannot_replace_witness_readback :
  let pending := issue (Nat.iter 9 succeed (start true)) in
  collect pending true SecondWrite true = pending.
Proof. reflexivity. Qed.

Example second_copy_failure_requires_recovery :
  collect (issue (Nat.iter 10 succeed (start true))) true SecondWrite false = Uncertain.
Proof. reflexivity. Qed.

Example full_control_acknowledges :
  ack true (Nat.iter (length order) succeed (start true)) = Acknowledged.
Proof. reflexivity. Qed.

Example displaced_owner_cannot_acknowledge :
  ack false (Nat.iter (length order) succeed (start true)) = Uncertain.
Proof. reflexivity. Qed.

Print Assumptions refusal_cannot_issue.
Print Assumptions waiting_retains_custody.
Print Assumptions wrong_step_cannot_advance.
Print Assumptions terminal_failure_is_not_refusal.
Print Assumptions acknowledgment_requires_complete_order.
