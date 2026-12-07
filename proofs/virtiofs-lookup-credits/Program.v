(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List NArith Bool Strings.String.
From TideGuest Require Import Credits.
Import ListNotations.
Local Open Scope N_scope.
Inductive guard := HasId | MayIncrement | HasSlot | Nonzero | Enough.
Definition holds limit slots old id n g := match g with HasId=>negb (id =? 0) | MayIncrement=>old <? max_count | HasSlot=>(0 <? old) || (slots <? limit) | Nonzero=>0 <? n | Enough=>n <=? old end.
Definition granting := [HasId;MayIncrement;HasSlot].
Definition debiting := [HasId;Nonzero;Enough].
Inductive change := Increment | Subtract.
Definition policy (op:op) := match op with Grant=>(granting,Increment) | Forget _=>(debiting,Subtract) end.
Definition result old n c := match c with Increment=>old+1 | Subtract=>old-n end.
Definition run limit slots old id op := let '(gs,c) := policy op in
 let n := match op with Grant=>0 | Forget n=>n end in
 if forallb (holds limit slots old id n) gs then Some (result old n c) else None.
Theorem refines_next lim slots old id op : run lim slots old id op=next lim slots old id op.
Proof. unfold run,next;destruct op;cbn [policy granting debiting forallb holds result];destruct (id =? 0),(old <? max_count), (0 <? old), (slots <? lim);simpl;auto;destruct (0 <? n),(n <=? old);reflexivity. Qed.
(* A normal stop permits a later queue on this same session. Abandoning a
   binding, losing a publication, or resetting the device cannot reopen it. *)
Definition after_queue s clean := if clean:bool then s else reset s.
Theorem uncertain_is_terminal s limit id cmd : step limit (after_queue s false) id cmd=(Closed,false).
Proof. reflexivity. Qed.
Theorem clean_keeps_exact_counts s : after_queue s true=s.
Proof. reflexivity. Qed.
Open Scope string_scope.
Definition token g := match g with HasId=>"id != 0" | MayIncrement=>"old < u64::MAX" | HasSlot=>"(old > 0 || slots < limit)" | Nonzero=>"n > 0" | Enough=>"n <= old" end.
Definition checks gs := String.concat " && " (List.map token gs).
Definition emit op := let '(gs,c) := policy op in
 "if " ++ checks gs ++ " { Some(" ++ (match c with Increment=>"old + 1" | Subtract=>"old - n" end) ++ ") } else { None }".
Set Printing Width 1000.
Redirect "grant" Eval vm_compute in emit Grant.
Redirect "debit" Eval vm_compute in emit (Forget 0).
