(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Bool Arith Lia.

(* Opaque numbers denote exact checked identities, not hash truncations.
   A retained index comes only from the same exclusive owner and confirmed
   publication. Equal boundary observations are not a proof of media health:
   objects read through the index still need their own frame/digest checks. *)
Record frontier := { member : nat; span : nat; selector : nat; receipt : nat;
                     pool : nat; reservation : nat; stop : nat }.
Definition frontier_eq (a b : frontier) : {a = b} + {a <> b}.
Proof. decide equality; apply Nat.eq_dec. Defined.

Inductive live := NeedAdmission | Retained (f : frontier) | Fenced.
Inductive event := TryWarm (actual : frontier) (zero : bool)
                 | IndependentAppend | Checkpoint | Confirmed (new : frontier)
                 | Uncertain.
Definition step (s : live) (e : event) : live :=
  match s with
  | Fenced => Fenced
  | _ => match e with
         | TryWarm actual zero =>
           match s with
           | Retained f => if frontier_eq f actual then
                             if zero then Retained f else Fenced
                           else Fenced
           | _ => NeedAdmission
           end
         | IndependentAppend | Checkpoint => NeedAdmission
         | Confirmed new => Retained new
         | Uncertain => Fenced
         end
  end.

Theorem warm_requires_exact_frontier old actual zero returned :
  step (Retained old) (TryWarm actual zero) = Retained returned ->
  old = actual /\ returned = old /\ zero = true.
Proof.
  change ((if frontier_eq old actual then
               if zero then Retained old else Fenced else Fenced) = Retained returned -> old = actual /\ returned = old /\ zero = true).
  destruct (frontier_eq old actual) as [same|different]; destruct zero; intros E; try discriminate.
  now injection E as <-.
Qed.

Theorem changed_boundary_fences old actual zero :
  old <> actual \/ zero = false ->
  step (Retained old) (TryWarm actual zero) = Fenced.
Proof.
  change ((old <> actual \/ zero = false) -> (if frontier_eq old actual then
                   if zero then Retained old else Fenced else Fenced) = Fenced).
  destruct (frontier_eq old actual), zero; intuition congruence.
Qed.

Theorem append_and_checkpoint_invalidate f :
  step (Retained f) IndependentAppend = NeedAdmission /\
  step (Retained f) Checkpoint = NeedAdmission.
Proof. auto. Qed.

Theorem fence_cannot_reacquire e : step Fenced e = Fenced.
Proof. reflexivity. Qed.

Theorem only_confirmation_establishes_frontier e f :
  step NeedAdmission e = Retained f -> e = Confirmed f.
Proof. destruct e; simpl; intros E; inversion E; reflexivity. Qed.

(* Re-entering the existing kernel planner burns the whole old reservation,
   exactly like cold admission. It may waste births, but cannot reuse any. *)
Theorem new_placement_excludes_old reserved last :
  last <= reserved -> last < S reserved.
Proof. lia. Qed.

Print Assumptions warm_requires_exact_frontier.
Print Assumptions changed_boundary_fences.
Print Assumptions append_and_checkpoint_invalidate.
Print Assumptions fence_cannot_reacquire.
Print Assumptions only_confirmation_establishes_frontier.
Print Assumptions new_placement_excludes_old.
