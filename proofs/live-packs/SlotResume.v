(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool Arith Lia Strings.String.
Import ListNotations.
(* same = exact writer incarnation, root stamp, frontier and open-pin serial.
   Consuming any prefix slot without changing the root invalidates the mark. *)
Inductive check := SameCut | Unspent | Reusable.
Definition checks := [SameCut;Unspent;Reusable].
Definition allowed (f:check->bool) := forallb f checks.
Lemma resumed_exact f : allowed f=true <-> forall c,f c=true.
Proof. unfold allowed; rewrite forallb_forall; split; intros H c; [apply H;destruct c;simpl;auto|auto]. Qed.
(* Applying a finite slice of a verified free-slot scan never tests more than
   the dispatch budget; a stopped scan cannot grant a partial result. *)
Definition advance (remaining budget:nat) := Nat.min remaining budget.
Lemma bounded r b : advance r b <= b /\ advance r b <= r.
Proof. unfold advance;lia. Qed.
Inductive installation := Valid | Complete.
Definition installation_checks := [Valid;Complete].
Definition gate (valid complete:bool) := forallb (fun c=>match c with Valid=>valid|Complete=>complete end) installation_checks.
Definition grant {A} (f:check->bool) (finished:bool) (candidates:list A) :=
 if gate (allowed f) finished then candidates else [].
Lemma published {A} f done xs (x:A) : In x (grant f done xs) -> done=true /\ (forall c,f c=true) /\ In x xs.
Proof. unfold grant,gate; destruct (allowed f) eqn:E,done;simpl;try tauto. pose proof ((proj1 (resumed_exact f)) E) as H;auto. Qed.
Local Open Scope string_scope.
Definition nm c:=match c with SameCut=>"same"|Unspent=>"unspent"|Reusable=>"reusable" end.
Set Printing Width 1000000.
Redirect "slot_resume" Eval vm_compute in (concat " && " (map nm checks)).
Definition and_expr := concat " && " (map (fun c=>match c with Valid=>"valid"|Complete=>"complete" end) installation_checks).
Redirect "slot_install" Eval vm_compute in and_expr.
