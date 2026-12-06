(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import NArith PeanoNat List Bool Lia Strings.String Numbers.DecimalString.
Import ListNotations.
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
(* The caller has verified the payload. A no-op needs neither replacement
   nor allocation, but cannot turn a failed verification into success. *)
Inductive change := Keep | Replace (zero:N).
Inductive program := IfSame (same different:change).
Definition policy := IfSame Keep (Replace 0%N).
Definition run p old new := match p with IfSame k r=>if Nat.eqb old new then k else r end.
Definition plan := run policy.
Definition execute n xs action := match action with
 | Keep=>xs | Replace z=>firstn n xs ++ repeat z (n-List.length xs) end.
Theorem keep_exact n m : plan n m=Keep <-> n=m.
Proof. unfold plan,policy,run;destruct (Nat.eqb_spec n m);intuition congruence. Qed.
Theorem plan_bytes n xs : execute n xs (plan (List.length xs) n)=resize n xs.
Proof. unfold plan,policy,run;destruct (Nat.eqb_spec (List.length xs) n) as [<-|H].
 - unfold execute,resize;rewrite firstn_all,Nat.sub_diag,app_nil_r;reflexivity.
 - reflexivity. Qed.
Local Open Scope string_scope.
Definition render c := match c with Keep=>"false" | Replace z=>
 "bytes.resize(size, " ++ NilZero.string_of_uint (N.to_uint z) ++ "); true" end.
Definition emit p := match p with IfSame k r=>
 "if bytes.len() == size { " ++ render k ++ " } else { " ++ render r ++ " }" end.
Set Printing Width 2000.
Redirect "resize-verified" Eval vm_compute in emit policy.
