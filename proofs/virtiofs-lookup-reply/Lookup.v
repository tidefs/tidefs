(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List NArith Strings.String Numbers.DecimalString.
From TideGuest Require Import Credits.
Import ListNotations.
Local Open Scope N_scope.
Inductive answer := Found (node:N) | Failed.
Definition prepare limit xs resolved := match resolved with
 | Found id => match step limit (Live xs) id Grant with
   | (Live ys,true)=>(ys,Found id) | _=>(xs,Failed) end
 | Failed=>(xs,Failed) end.
Theorem positive_has_one_new_credit limit xs r ys id :
 prepare limit xs r=(ys,Found id) -> count ys id=count xs id+1 /\ count ys id<=max_count.
Proof. destruct r as [node|];cbn [prepare]; [|discriminate].
 destruct (step limit (Live xs) node Grant) as [[zs|] [|]] eqn:E;try discriminate.
 intro H;inversion H;subst;now apply (exact_grant limit xs). Qed.
Theorem error_grants_nothing limit xs r ys : prepare limit xs r=(ys,Failed) -> ys=xs.
Proof. destruct r;cbn [prepare];[destruct (step _ _ _ _) as [[zs|] [|]]|];congruence. Qed.
Inductive action := Entry | Header | Used | Release.
Definition writes r := match r with Found _=>[Entry;Header;Used;Release] | Failed=>[Header;Used;Release] end.
Fixpoint attempts (ok:action->bool) xs := match xs with []=>[] | x::rest=>x::(if ok x then attempts ok rest else []) end.
Theorem positive_release_after_body_header_used id ok : In Release (attempts ok (writes (Found id))) ->
 ok Entry=true /\ ok Header=true /\ ok Used=true.
Proof. cbn;destruct (ok Entry),(ok Header),(ok Used),(ok Release);simpl;intuition discriminate. Qed.
Theorem failed_reply_has_no_entry ok : ~In Entry (attempts ok (writes Failed)).
Proof. cbn;destruct (ok Header),(ok Used),(ok Release);simpl;intuition discriminate. Qed.
Definition bytes r:N := match r with Found _=>144 | Failed=>16 end.
Theorem visible_positive limit xs r ys id ok : prepare limit xs r=(ys,Found id) ->
 In Release (attempts ok (writes (Found id))) ->
 count ys id=count xs id+1 /\ ok Entry=true /\ ok Header=true /\ ok Used=true.
Proof. intros P R. apply positive_has_one_new_credit in P. apply positive_release_after_body_header_used in R. tauto. Qed.
Open Scope string_scope.
Definition token a := match a with Entry=>"out.entry(entry)?;" | Header=>"out.header(written, errno)?;" | Used=>"used.element(written)?;" | Release=>"used.release()?;" end.
Definition emit r := "{ let written = " ++ NilZero.string_of_uint (N.to_uint (bytes r)) ++ "; " ++ String.concat " " (List.map token (writes r)) ++ " Ok(()) }".
Set Printing Width 1000.
Redirect "positive" Eval vm_compute in emit (Found 2).
Redirect "negative" Eval vm_compute in emit Failed.
(* The same decision tree both interprets the grant result and renders the
   code inside Result::and_then. Existing resolution errors bypass the tree. *)
Inductive decision := ReturnEntry | NoCredit | IfGranted (yes no:decision).
Definition reserve := IfGranted ReturnEntry NoCredit.
Fixpoint interpret (p:decision) id granted := match p with
 | ReturnEntry=>Found id | NoCredit=>Failed
 | IfGranted yes no=>if granted:bool then interpret yes id granted else interpret no id granted end.
Definition route limit xs resolved := match resolved with
 | Found id=>let '(s,g) := step limit (Live xs) id Grant in
   match s with Live ys=>(ys,interpret reserve id g) | Closed=>(xs,Failed) end
 | Failed=>(xs,Failed) end.
Theorem route_refines_prepare limit xs r : route limit xs r=prepare limit xs r.
Proof. destruct r; [|reflexivity]. unfold route,prepare,step.
 destruct(next _ _ _ _ _);reflexivity. Qed.
Fixpoint emit_decision p := match p with ReturnEntry=>"Ok(entry)" | NoCredit=>"Err(12)"
 | IfGranted yes no=>"if credits.grant(id).is_ok() { " ++ emit_decision yes ++ " } else { " ++ emit_decision no ++ " }" end.
Redirect "prepare" Eval vm_compute in emit_decision reserve.
