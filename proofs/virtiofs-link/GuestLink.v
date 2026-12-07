(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import NArith List Bool Lia Strings.String Numbers.DecimalString.
From TideGuest Require Import Credits.
Import ListNotations.
Local Open Scope N_scope.
(* First reserve capacity on an existing row; only a verified positive entry
   installs that credit. A lost transport reply does not roll back storage. *)
Definition reserve limit xs id := if count xs id =? 0 then None else
 match step limit (Live xs) id Grant with (Live ys,true)=>Some ys | _=>None end.
Definition perform limit xs id (storage:bool) := match reserve limit xs id with
 | Some ys=>if storage then (ys,true,true) else (xs,true,false)
 | None=>(xs,false,false) end.
Theorem refused_credit_skips_storage l xs id b : reserve l xs id=None ->
 perform l xs id b=(xs,false,false).
Proof. unfold perform;intros ->;reflexivity. Qed.
Theorem failed_entry_no_credit l xs id b ys called :
 perform l xs id b=(ys,called,false) -> ys=xs.
Proof. unfold perform; destruct (reserve l xs id),b;congruence. Qed.
Theorem positive_exact l xs id b ys called : perform l xs id b=(ys,called,true) ->
 b=true /\ called=true /\ 0<count xs id /\ count ys id=count xs id+1 /\ count ys id<=max_count.
Proof. unfold perform,reserve. destruct (count xs id =? 0) eqn:E;[discriminate|].
 destruct (step l (Live xs) id Grant) as [[zs|] [|]] eqn:S;try discriminate.
 destruct b;[|discriminate]. intros H;inversion H;subst.
 apply N.eqb_neq in E. pose proof (exact_grant _ _ _ _ S). intuition lia. Qed.
(* A second name for the same source does not need a new ledger row. *)
Theorem full_table_can_link xs id : id<>0 -> 0<count xs id<max_count ->
 perform (N.of_nat (List.length xs)) xs id true = (put xs id (count xs id+1),true,true).
Proof. intros I [P B]. unfold perform,reserve,step,next.
 assert (NZ:count xs id<>0) by lia.
 rewrite (proj2 (N.eqb_neq _ _) NZ),
         (proj2 (N.eqb_neq _ _) I), (proj2 (N.ltb_lt _ _) P), (proj2 (N.ltb_lt _ _) B);reflexivity. Qed.
Local Open Scope string_scope.
(* Emit the same early-return order for an exclusive borrow of the credit row.
   lookup-grant.inc is checked separately against the Credits model. *)
Inductive stage := Capacity | VerifiedEntry | Install | Reply.
Definition sequence := [Capacity;VerifiedEntry;Install;Reply].
Definition rust s := match s with
 | Capacity=>"let next = include!(""lookup-grant.inc"").ok_or(12)?; "
 | VerifiedEntry=>"let result = op()?; " | Install=>"*row = next; " | Reply=>"Ok(result)" end.
Fixpoint emit stages := match stages with []=>"" | s::rest=>rust s ++ emit rest end.
Set Printing Width 2000.
Redirect "link-credit" Eval vm_compute in "{ " ++ emit sequence ++ " }".
