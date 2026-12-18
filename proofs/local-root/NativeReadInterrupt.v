(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

(* One slot in one FUSE session. Terminal comes from the exact provider
   channel; timeout or a protocol error takes the fence path instead. *)
Inductive Slot := Free | Loan (unique : nat) (reply_live : bool) | Fenced.
Inductive Effect := NoneYet | InterruptReply | CheckAndAdvance | Discard.

Definition interrupt (s : Slot) (target : nat) : Slot * Effect :=
  match s with
  | Loan u true => if target =? u then (Loan u false, InterruptReply) else (s, NoneYet)
  | _ => (s, NoneYet)
  end.

Definition provider (s : Slot) (terminal : bool) : Slot * Effect :=
  match s, terminal with
  | Loan _ false, true => (Free, Discard)
  | Loan _ true, true => (s, CheckAndAdvance)
  | _, _ => (s, NoneYet)
  end.

Definition unknown_outcome s := match s with Loan _ _ => Fenced | _ => s end.
Definition may_admit s := match s with Free => true | _ => false end.

Theorem interrupted_request_keeps_its_slot_and_cannot_reply_again u :
  interrupt (Loan u true) u = (Loan u false, InterruptReply) /\
  interrupt (Loan u false) u = (Loan u false, NoneYet) /\
  may_admit (Loan u false) = false.
Proof. simpl. rewrite Nat.eqb_refl. auto. Qed.

Theorem other_request_does_not_consume_authority u target live :
  target <> u -> interrupt (Loan u live) target = (Loan u live, NoneYet).
Proof. intros H. destruct live; simpl; [apply Nat.eqb_neq in H; now rewrite H|reflexivity]. Qed.

Theorem interrupted_stage_cannot_post_successor u terminal :
  snd (provider (Loan u false) terminal) <> CheckAndAdvance.
Proof. destruct terminal; discriminate. Qed.

Theorem interrupted_slot_only_retires_on_terminal_status u terminal :
  may_admit (fst (provider (Loan u false) terminal)) = true -> terminal = true.
Proof. intros H. destruct terminal; [reflexivity|discriminate]. Qed.

Theorem uncertain_outcome_fences_before_reuse u live :
  may_admit (unknown_outcome (Loan u live)) = false.
Proof. reflexivity. Qed.

Print Assumptions interrupted_request_keeps_its_slot_and_cannot_reply_again.
Print Assumptions other_request_does_not_consume_authority.
Print Assumptions interrupted_stage_cannot_post_successor.
Print Assumptions interrupted_slot_only_retires_on_terminal_status.
Print Assumptions uncertain_outcome_fences_before_reuse.
