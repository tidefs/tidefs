(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List NArith Strings.String Numbers.DecimalString.
From TideGuest Require Import Credits.
Import ListNotations.
Local Open Scope N_scope.
Inductive answer := Found (node:N) | Failed (errno:N).
Definition no_credit:N := 12.
Definition prepare limit xs resolved := match resolved with
 | Found id => match step limit (Live xs) id Grant with
   | (Live ys,true)=>(ys,Found id) | _=>(xs,Failed no_credit) end
 | Failed e=>(xs,Failed e) end.
Theorem positive_has_one_new_credit limit xs r ys id :
 prepare limit xs r=(ys,Found id) -> count ys id=count xs id+1 /\ count ys id<=max_count.
Proof. destruct r as [node|e];cbn [prepare]; [|discriminate].
 destruct (step limit (Live xs) node Grant) as [[zs|] [|]] eqn:E;try discriminate.
 intro H;inversion H;subst;now apply (exact_grant limit xs). Qed.
Theorem error_grants_nothing limit xs r ys e : prepare limit xs r=(ys,Failed e) -> ys=xs.
Proof. destruct r;cbn [prepare];[destruct (step _ _ _ _) as [[zs|] [|]]|];congruence. Qed.
Inductive action := Entry | Header | Used | Release.
Definition writes r := match r with Found _=>[Entry;Header;Used;Release] | Failed _=>[Header;Used;Release] end.
Fixpoint attempts (ok:action->bool) xs := match xs with []=>[] | x::rest=>x::(if ok x then attempts ok rest else []) end.
Theorem positive_release_after_body_header_used id ok : In Release (attempts ok (writes (Found id))) ->
 ok Entry=true /\ ok Header=true /\ ok Used=true.
Proof. cbn;destruct (ok Entry),(ok Header),(ok Used),(ok Release);simpl;intuition discriminate. Qed.
Theorem failed_reply_has_no_entry e ok : ~In Entry (attempts ok (writes (Failed e))).
Proof. cbn;destruct (ok Header),(ok Used),(ok Release);simpl;intuition discriminate. Qed.
Definition bytes r:N := match r with Found _=>144 | Failed _=>16 end.
Theorem visible_positive limit xs r ys id ok : prepare limit xs r=(ys,Found id) ->
 In Release (attempts ok (writes (Found id))) ->
 count ys id=count xs id+1 /\ ok Entry=true /\ ok Header=true /\ ok Used=true.
Proof. intros P R. apply positive_has_one_new_credit in P. apply positive_release_after_body_header_used in R. tauto. Qed.
Open Scope string_scope.
Definition token a := match a with Entry=>"out.entry(entry)?;" | Header=>"out.header(written, errno)?;" | Used=>"used.element(written)?;" | Release=>"used.release()?;" end.
Definition emit r := "{ let written = " ++ NilZero.string_of_uint (N.to_uint (bytes r)) ++ "; " ++ String.concat " " (List.map token (writes r)) ++ " Ok(()) }".
Set Printing Width 1000.
Redirect "positive" Eval vm_compute in emit (Found 2).
Redirect "negative" Eval vm_compute in emit (Failed no_credit).
(* Only a resolved inode reaches the grant decision. Existing resolution
   errors bypass it in both the model and the emitted Result::and_then. *)
Inductive decision := ReturnEntry | NoCredit | IfGranted (yes no:decision).
Definition reserve := IfGranted ReturnEntry NoCredit.
Fixpoint interpret (p:decision) id granted := match p with
 | ReturnEntry=>Found id | NoCredit=>Failed no_credit
 | IfGranted yes no=>if granted:bool then interpret yes id granted else interpret no id granted end.
Definition route limit xs resolved := match resolved with
 | Found id=>let '(s,g) := step limit (Live xs) id Grant in
   match s with Live ys=>(ys,interpret reserve id g) | Closed=>(xs,Failed no_credit) end
 | Failed e=>(xs,Failed e) end.
Theorem route_refines_prepare limit xs r : route limit xs r=prepare limit xs r.
Proof. destruct r; [|reflexivity]. unfold route,prepare,step.
 destruct(next _ _ _ _ _);reflexivity. Qed.
(* Saturation limits distinct inodes, not path lookups. A failed name
   resolution never consults the ledger or changes the original errno. *)
Theorem resolution_error_preserved lim xs e : route lim xs (Failed e)=(xs,Failed e).
Proof. reflexivity. Qed.
Theorem full_new_inode lim xs id : N.of_nat (List.length xs)=lim -> count xs id=0 ->
  route lim xs (Found id)=(xs,Failed no_credit).
Proof. intros <- Z. rewrite route_refines_prepare. unfold prepare,step,next.
  rewrite Z, !N.ltb_irrefl; destruct (N.eqb id 0);reflexivity. Qed.
Theorem full_held_inode xs id : id<>0 -> 0<count xs id<max_count ->
  route (N.of_nat (List.length xs)) xs (Found id)=(put xs id (count xs id+1),Found id).
Proof. intros I [P B]. rewrite route_refines_prepare. unfold prepare,step,next.
  rewrite (proj2 (N.eqb_neq _ _) I), (proj2 (N.ltb_lt _ _) P), (proj2 (N.ltb_lt _ _) B);reflexivity. Qed.
Fixpoint emit_decision p := match p with ReturnEntry=>"Ok(entry)" | NoCredit=>"Err(" ++ NilZero.string_of_uint (N.to_uint no_credit) ++ ")"
 | IfGranted yes no=>"if credits.grant(id).is_ok() { " ++ emit_decision yes ++ " } else { " ++ emit_decision no ++ " }" end.
Redirect "prepare" Eval vm_compute in ("resolved.and_then(|(id, entry)| " ++ emit_decision reserve ++ ")").
