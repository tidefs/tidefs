(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool List.
Import ListNotations.
(* One exclusive, non-SQPOLL read/write SQE. A wait status is not a receipt.
   [unconsumed] means the sole published SQE is still in the private SQ. *)
Inductive action := Finish | WaitAgain | CloseUnsubmitted | Stop.
Definition decide (matched hard_error unconsumed:bool) :=
 if matched then Finish else if hard_error then
   if unconsumed then CloseUnsubmitted else Stop
 else WaitAgain.
Theorem finish_receipt m h u : decide m h u = Finish <-> m = true.
Proof. destruct m,h,u; simpl; intuition congruence. Qed.
Theorem discard_exact m h u : decide m h u = CloseUnsubmitted <->
 m = false /\ h = true /\ u = true.
Proof. destruct m,h,u; simpl; intuition congruence. Qed.
Inductive permits_return : list action -> Prop :=
| done : permits_return [Finish]
| closed : permits_return [CloseUnsubmitted]
| waited xs : permits_return xs -> permits_return (WaitAgain::xs).
Theorem return_requires_retirement xs : permits_return xs ->
 exists retries last, xs = repeat WaitAgain retries ++ [last] /\
 (last = Finish \/ last = CloseUnsubmitted).
Proof. intros H; induction H as [| |xs H [n [last [-> E]]]].
 - exists 0, Finish; auto.
 - exists 0, CloseUnsubmitted; auto.
 - exists (S n), last; auto. Qed.

Record observation := Observed { matched:bool; hard:bool; pending:bool }.
Definition observed o := decide (matched o) (hard o) (pending o).
(* Connect the permitted control paths to the actual observations at their end. *)
Theorem returning_trace os : permits_return (map observed os) ->
 exists prefix final, os = prefix ++ [final] /\
 (matched final = true \/ (hard final = true /\ pending final = true)).
Proof.
 intros H. apply return_requires_retirement in H as [n [a [E Last]]].
 induction os as [|o tail IH] using rev_ind.
 - destruct n; discriminate E.
 - rewrite map_app in E. simpl map in E.
   apply app_inj_tail in E as [_ A]. exists tail,o; split; [reflexivity|].
   unfold observed in A. destruct Last as [F | C].
   + rewrite F in A. left. now apply finish_receipt in A.
   + rewrite C in A. right. apply discard_exact in A. tauto.
Qed.
