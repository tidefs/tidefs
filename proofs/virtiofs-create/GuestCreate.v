(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import NArith List Bool Lia Strings.String Numbers.DecimalString.
From TideGuest Require Handles.
Import ListNotations.
Local Open Scope N_scope.
(* A single CREATE needs space in both tables before invoking the writer.
   None denotes refusal, not an instruction to create without an open reply. *)
(* The ledger owns this choice; the writer is a continuation, not a value
   computed before the check. The handle table has already checked its own capacity. *)
Inductive admission := Prepare | NoRoom.
Inductive decision := IfRoom (yes no:admission).
Definition fresh := IfRoom Prepare NoRoom.
Definition choose used cap := match fresh with IfRoom yes no=>if used <? cap then yes else no end.
Definition admit {A:Type} used cap (prepare:unit->A) (refuse:A) :=
  match choose used cap with Prepare=>prepare tt | NoRoom=>refuse end.
Theorem full_refuses_before_prepare {A:Type} used cap (f:unit->A) err :
  cap <= used -> choose used cap = NoRoom /\ admit used cap f err = err.
Proof. intro H;unfold admit,choose;rewrite (proj2 (N.ltb_ge _ _) H);split;reflexivity. Qed.
Definition plan limit slots last ledger_limit ledger_used :=
 match Handles.next limit slots last with None=>None | Some h=>
 admit ledger_used ledger_limit (fun _=>Some h) None end.
Theorem plan_exact lim slots last cap used h : plan lim slots last cap used=Some h <->
 slots<lim /\ last<Handles.max_id /\ used<cap /\ h=last+1.
Proof. unfold plan,admit,choose,Handles.next;destruct (N.ltb_spec slots lim), (N.ltb_spec last Handles.max_id), (N.ltb_spec used cap);cbn;split;intro Evidence;try discriminate;intuition congruence || lia. Qed.
(* These guards run before either table or storage is changed. The parsed
   access flags and canonical permission bits are not namespace authority. *)
Inductive guard := Owner | Writer | Permission | Parent.
Definition rules := [(Owner,13);(Writer,30);(Permission,1);(Parent,20)].
Fixpoint refused (test:guard->bool) rs : option N := match rs with []=>None
 | (g,e)::xs=>if test g then refused test xs else Some e end.
Definition test (o w p root:bool) g := match g with Owner=>o | Writer=>w | Permission=>p | Parent=>root end.
Theorem admitted_exact o w p r : refused (test o w p r) rules=None <-> o=true /\ w=true /\ p=true /\ r=true.
Proof. destruct o,w,p,r;cbn;intuition discriminate. Qed.
Local Open Scope string_scope.
Definition bad g := match g with Owner=>"request_owner != persona.owner" | Writer=>"!view.is_writable()" | Permission=>"!persona.grant.permits(Grant::CREATE)" | Parent=>"parent != 1" end.
Fixpoint render rs := match rs with []=>"{ None }" | (g,e)::xs=>"if " ++ bad g ++ " { Some(" ++ NilZero.string_of_uint (N.to_uint e) ++ ") } else " ++ render xs end.
Definition arm a := match a with Prepare=>"create(self)" | NoRoom=>"Err(12)" end.
Definition credit := match fresh with IfRoom yes no=>
 "if self.rows.len() < self.limit { " ++ arm yes ++ " } else { " ++ arm no ++ " }" end.
Set Printing Width 2000.
Redirect "create-gate" Eval vm_compute in render rules.
Redirect "create-credit" Eval vm_compute in credit.
