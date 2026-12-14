(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List.
Import ListNotations.

(* One stable attachment order under the Pool lock. Eligibility gates work,
   not cursor advancement; an idle, fenced or read-only child cannot stall
   the next child. A detached child is absent from the current roster. *)
Definition advance (primary : nat) (children : list nat) (after : option nat) :=
  match after with
  | None => primary
  | Some id =>
      match (if Nat.eqb id primary then children else filter (Nat.ltb id) children) with
      | [] => primary
      | child :: _ => child
      end
  end.

Definition run_turn (selected : nat) (eligible : nat -> bool) :=
  if eligible selected then Some selected else None.

Theorem turn_selects_only_primary_or_attached primary children after :
  advance primary children after = primary \/ In (advance primary children after) children.
Proof.
  destruct after as [id|]; simpl; auto.
  destruct (Nat.eqb id primary).
  - destruct children; simpl; auto.
  - destruct (filter (Nat.ltb id) children) as [|child rest] eqn:Found; auto.
    right. assert (Present : In child (filter (Nat.ltb id) children)) by (rewrite Found; now left).
    now apply filter_In in Present as [Present _].
Qed.

Theorem ineligible_attachment_has_no_handoff selected eligible :
  eligible selected = false -> run_turn selected eligible = None.
Proof. intro Refused. unfold run_turn. now rewrite Refused. Qed.

(* Leg completeness is supplied by the existing raw Pool authority. This
   admission model does not certify receipts or release physical records. *)
Definition mirror_child_eligible writable left right := writable && left && right.

Theorem mirror_turn_requires_both_legs selected writable left right :
  run_turn selected (fun _ => mirror_child_eligible writable left right) = Some selected ->
  writable = true /\ left = true /\ right = true.
Proof. destruct writable, left, right; simpl; intro Run; try discriminate; auto. Qed.

Theorem skipped_child_does_not_repeat_before_primary primary children id :
  id <> primary ->
  advance primary children (Some id) = primary \/ id < advance primary children (Some id).
Proof.
  intro Other. apply Nat.eqb_neq in Other. simpl. rewrite Other.
  destruct (filter (Nat.ltb id) children) as [|child rest] eqn:Found; auto.
  assert (Present : In child (filter (Nat.ltb id) children)) by (rewrite Found; now left).
  apply filter_In in Present as [_ Later]. right. now apply Nat.ltb_lt.
Qed.
