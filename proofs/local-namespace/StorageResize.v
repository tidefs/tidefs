(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import NArith PeanoNat List Bool Lia Strings.String.
(* Abstract Vec::resize(length, 0) on initialized bytes. In particular a
   subsequent grow does not expose the suffix that shrink discarded. *)
Definition resize (n:nat) (xs:list N) := firstn n xs ++ repeat 0%N (n - List.length xs).
Theorem resize_length n xs : List.length (resize n xs)=n.
Proof. unfold resize;rewrite length_app,length_firstn,repeat_length;lia. Qed.
Theorem regrow_prefix cut grow xs : cut<=List.length xs -> cut<=grow ->
 resize grow (resize cut xs)=firstn cut xs ++ repeat 0%N (grow-cut).
Proof. intros C G. unfold resize at 2;replace (cut-List.length xs) with 0 by lia.
 simpl. rewrite app_nil_r. unfold resize; rewrite length_firstn,Nat.min_l by lia.
 rewrite firstn_all2;[reflexivity|rewrite length_firstn;lia]. Qed.

(* Only an admitted size on a linked inode reaches this operation. A verified
   read is required even if no replacement is needed. *)
Definition resize_with {V A:Type} (read:(V->A)->A) (choose:V->A->A->A)
 (keep:A) (replace:V->A) := read (fun v=>choose v keep (replace v)).
Inductive outcome := ReadFault | Unchanged | Submit (next:list N).
Definition run n (observed:option (list N)) := resize_with
 (fun k=>match observed with None=>ReadFault | Some xs=>k xs end)
 (fun xs a b=>if Nat.eqb (List.length xs) n then a else b)
 Unchanged (fun xs=>Submit (resize n xs)).
Theorem unchanged_exact n observed : run n observed=Unchanged <->
 exists xs, observed=Some xs /\ List.length xs=n.
Proof. unfold run,resize_with; destruct observed as [xs|].
 - destruct (Nat.eqb_spec (List.length xs) n); split; intro H; try discriminate;
   [exists xs;auto|reflexivity|destruct H as [? [E L]];congruence].
 - split;[discriminate|intros [? [E _]];discriminate]. Qed.
Theorem changed_submits n xs : List.length xs<>n -> run n (Some xs)=Submit (resize n xs).
Proof. intro H; unfold run,resize_with;rewrite (proj2 (Nat.eqb_neq _ _) H);reflexivity. Qed.
Theorem unverified_fault n : run n None=ReadFault. Proof. reflexivity. Qed.
Local Open Scope string_scope.
Definition emit := resize_with
 (fun k=>"{ let mut bytes = pool.read_handle(h)?; " ++ k "bytes" ++ " }")
 (fun bytes a b=>"if " ++ bytes ++ ".len() == size as usize { " ++ a ++ " } else { " ++ b ++ " }")
 "Ok(())" (fun bytes=>bytes ++ ".resize(size as usize, 0); pool.replace_inode(*id, n, &" ++ bytes ++ ")?; Ok(())").
Set Printing Width 2000.
Redirect "storage-resize" Eval vm_compute in emit.
