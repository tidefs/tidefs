(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.
(* None denotes live service, not a budget of zero. Each poll, including an
   idle timeout, consumes one unit. Control commands and backend I/O are not
   bounded by the data-ring timeout. *)
Inductive decision := Stop | Wait (rest:option nat).
Definition next budget := match budget with Some 0=>Stop | Some (S n)=>Wait (Some n) | None=>Wait None end.
Fixpoint spend (ticks:nat) (budget:option nat) := match ticks with
 |0=>0 |S k=>match next budget with Stop=>0|Wait r=>S(spend k r) end end.
Theorem bounded k n : spend k (Some n)=Nat.min k n.
Proof. revert n;induction k;intros [|n];simpl;auto. Qed.
Theorem live k : spend k None=k.
Proof. induction k;simpl;auto. Qed.
Record sample := Seen { started:bool; complete:bool; positive:bool; quiet:bool; healthy:bool }.
Inductive guard := Started | Complete | Positive | Quiet | Healthy.
Definition gates := [Started;Complete;Positive;Quiet;Healthy].
Definition ok e k := match k with Started=>started e|Complete=>complete e|Positive=>positive e|Quiet=>quiet e|Healthy=>healthy e end.
Definition idle e := forallb (ok e) gates.
Definition evidence start limit polls cqes healthy := Seen start (match limit with None=>false|Some n=>Nat.eqb polls n end) (negb (Nat.eqb polls 0)) (Nat.eqb cqes 0) healthy.
Theorem idle_exact s l p c h : idle(evidence s l p c h)=true <->
 s=true /\ l=Some p /\ 0<p /\ c=0 /\ h=true.
Proof. destruct l as [n|];unfold idle,evidence,gates;cbn [forallb ok started complete positive quiet healthy];rewrite !andb_true_iff,?negb_true_iff,?Nat.eqb_neq,?Nat.eqb_eq;split;intros H;intuition (try congruence;try lia). Qed.

(* The wait is not a request receipt. An interruption permits the same CQE
   drain as an empty timeout but is not evidence of a completed observation. *)
Inductive poll_result := Ready | TimedOut | Interrupted | Failed.
Definition completed_poll r : option bool :=
  match r with
  | Ready | TimedOut => Some true
  | Interrupted => Some false
  | Failed => None
  end.

Theorem interrupted_drains_without_counting :
  completed_poll Interrupted = Some false.
Proof. reflexivity. Qed.

Theorem completed_poll_exact r :
  completed_poll r = Some true <-> r = Ready \/ r = TimedOut.
Proof. destruct r; simpl; intuition discriminate. Qed.

Theorem fatal_poll_exact r : completed_poll r = None <-> r = Failed.
Proof. destruct r; simpl; intuition discriminate. Qed.
