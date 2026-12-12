(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat.

(* A slot stores a unique live registration (represented here by a fresh
   token). Opening an idle handle does not allocate this request resource. *)
Definition acquire (slot : option nat) (token : nat) :=
  match slot with None => Some token | Some _ => slot end.
Definition release (slot : option nat) (token : nat) :=
  match slot with
  | Some current => if current =? token then None else slot
  | None => None
  end.
Definition accept (slot : option nat) (token : nat) :=
  match slot with Some current => current =? token | None => false end.

Theorem no_replacement_while_registered : forall current next,
  acquire (Some current) next = Some current.
Proof. reflexivity. Qed.

Theorem late_drop_keeps_reused_slot : forall old next,
  next <> old -> release (acquire None next) old = Some next.
Proof. intros old next distinct. simpl. now apply Nat.eqb_neq in distinct; rewrite distinct. Qed.

Theorem withdrawn_reply_does_not_match : forall old next,
  next <> old -> accept (acquire None next) old = false.
Proof. intros old next distinct. simpl. now apply Nat.eqb_neq. Qed.

Theorem terminal_drop_rearms_slot : forall current next,
  acquire (release (Some current) current) next = Some next.
Proof. intros. simpl. now rewrite Nat.eqb_refl. Qed.

Print Assumptions no_replacement_while_registered.
Print Assumptions late_drop_keeps_reused_slot.
Print Assumptions withdrawn_reply_does_not_match.
Print Assumptions terminal_drop_rearms_slot.
