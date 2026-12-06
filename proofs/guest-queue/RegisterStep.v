(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool.Bool Lists.List Strings.String.
From TideGuest Require Import QueueLifetime TicketGuard.
Import ListNotations.
Open Scope nat_scope.


(* Numeric ABI of the register owner. Only the canonical encoding is needed
   for refinement. Refusal neither changes the bank nor issues a capability. *)
Record bank := B { reg_epoch : nat; reg_serial : nat; reg_phase : nat; reg_head : nat }.
Definition encode q := B (epoch q) (serial q) (phase_tag (mode q)) (active_head (mode q)).
Inductive answer := Denied | Accepted | Issued (t : ticket).
Definition observed old ev (next : option state) : bank * answer :=
  match next with
  | None => (encode old, Denied)
  | Some q => (encode q, match ev with Admit h => Issued (T (epoch q) (serial q) h) | _ => Accepted end)
  end.
Inductive verb := CBind | CAdmit | CTouch | CFinish | CStop | CAck.
Definition inputs ev := match ev with
| Bind => (CBind, T 0 0 0) | Admit h => (CAdmit, T 0 0 h)
| Touch t _ => (CTouch, t) | Finish t _ => (CFinish, t)
| Stop => (CStop, T 0 0 0) | AckStop => (CAck, T 0 0 0) end.
Definition verb_eq (x y:verb) : bool := match x,y with
| CBind,CBind | CAdmit,CAdmit | CTouch,CTouch | CFinish,CFinish | CStop,CStop | CAck,CAck => true | _,_ => false end.
Inductive tag := PUnbound | PReady | PServing | PDraining | PQuiet.
Definition code p := match p with PUnbound=>0 | PReady=>1 | PServing=>2 | PDraining=>3 | PQuiet=>4 end.
Inductive test := Always | EpochRoom | RequestRoom | CurrentTicket.
Definition test_denote limit slots b t g := match g with
| Always => true | EpochRoom => reg_epoch b <? limit
| RequestRoom => (reg_serial b <? limit) && (descriptor t <? slots)
| CurrentTicket => matches_ticket (reg_epoch b) (reg_serial b) (reg_head b) t end.
Inductive counter_op := Hold | Clear | Increment.
Inductive head_op := KeepHead | ClearHead | InputHead.
Inductive reply_op := Reject | Accept | Issue.
Record edit := Edit { edit_epoch : counter_op; edit_serial : counter_op; edit_phase : option tag;
                      edit_head : head_op; edit_reply : reply_op }.
Definition count op v := match op with Hold=>v | Clear=>0 | Increment=>S v end.
Definition perform u b t : bank * answer :=
  let e := count (edit_epoch u) (reg_epoch b) in
  let s := count (edit_serial u) (reg_serial b) in
  let h := match edit_head u with KeepHead=>reg_head b | ClearHead=>0 | InputHead=>descriptor t end in
  let p := match edit_phase u with Some tag=>code tag | None=>reg_phase b end in
  (B e s p h, match edit_reply u with Reject => Denied | Accept => Accepted | Issue => Issued (T e s h) end).
Definition no_edit := Edit Hold Hold None KeepHead Reject.
Definition move p := Edit Hold Hold (Some p) ClearHead Accept.
Record row := Row { from_tag : tag; cmd : verb; guard_test : test; update : edit }.
Definition rules := [
  Row PUnbound CBind EpochRoom (Edit Increment Clear (Some PReady) ClearHead Accept);
  Row PReady CAdmit RequestRoom (Edit Hold Increment (Some PServing) InputHead Issue);
  Row PServing CTouch CurrentTicket (Edit Hold Hold None KeepHead Accept);
  Row PDraining CTouch CurrentTicket (Edit Hold Hold None KeepHead Accept);
  Row PServing CFinish CurrentTicket (move PReady);
  Row PDraining CFinish CurrentTicket (move PQuiet);
  Row PReady CStop Always (move PQuiet);
  Row PServing CStop Always (Edit Hold Hold (Some PDraining) KeepHead Accept);
  Row PQuiet CAck Always (move PUnbound) ].
Fixpoint select (rows : list row) limit slots b v t := match rows with
| [] => no_edit
| r::rest => if (reg_phase b =? code (from_tag r)) && verb_eq v (cmd r) && test_denote limit slots b t (guard_test r)
             then update r else select rest limit slots b v t end.
Definition dispatch limit slots b v t := perform (select rules limit slots b v t) b t.

(* Universal, including refusal and the exact ticket returned on admission. *)
Theorem dispatch_exact limit slots q ev :
  let '(v,t) := inputs ev in
  dispatch limit slots (encode q) v t = observed q ev (eval limit slots q ev).
Proof.
  destruct q as [e s m], m, ev;
    cbv beta iota zeta delta [inputs dispatch select rules encode observed eval test_denote code
         from_tag cmd guard_test update reg_epoch reg_serial reg_phase reg_head
         phase_tag active_head mode epoch serial descriptor verb_eq andb Nat.eqb perform count edit_epoch edit_serial edit_phase edit_head edit_reply no_edit move];
    repeat match goal with |- context [if ?c then _ else _] => destruct c eqn:? end; reflexivity.
Qed.

(* The adapter may submit refused events; they stutter and remain observable
   as Denied. This connects an arbitrary finite call sequence, not just paths
   of accepted commands, to the same successive bank states and replies. *)
Definition reference_one limit slots q ev : state * answer :=
  let next := eval limit slots q ev in
  (match next with None=>q | Some q'=>q' end, snd (observed q ev next)).
Fixpoint reference_calls limit slots q calls : state * list answer := match calls with
| [] => (q,[])
| ev::rest => let '(mid,a) := reference_one limit slots q ev in
              let '(last,more) := reference_calls limit slots mid rest in (last,a::more) end.
Fixpoint register_calls limit slots b calls : bank * list answer := match calls with
| [] => (b,[])
| ev::rest => let '(v,t) := inputs ev in let '(mid,a) := dispatch limit slots b v t in
              let '(last,more) := register_calls limit slots mid rest in (last,a::more) end.
Theorem calls_refine limit slots calls q :
  register_calls limit slots (encode q) calls =
  let '(last,replies) := reference_calls limit slots q calls in (encode last,replies).
Proof.
  revert q; induction calls as [|ev rest IH]; intros q; [reflexivity|].
  cbn [register_calls reference_calls reference_one].
  pose proof (dispatch_exact limit slots q ev) as E.
  destruct (inputs ev) as [v t]; rewrite E; unfold reference_one.
  destruct (eval limit slots q ev) as [next|]; destruct ev; cbn [observed snd];
    rewrite IH; destruct (reference_calls limit slots _ rest); reflexivity.
Qed.
