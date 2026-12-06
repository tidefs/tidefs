(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List NArith PeanoNat.
Import ListNotations.
Local Open Scope bool_scope.
(* Input is the whole, verified chunk after overwriting the request window,
   including any unchanged prefix and suffix. None means no map entry. *)
Inductive byte_test := DifferentFrom (value:N).
Definition test_byte t b := match t with DifferentFrom v=>negb (N.eqb b v) end.
Definition policy := DifferentFrom 0%N.
Definition stored (image:list N) := existsb (test_byte policy) image.
Definition encode image := if stored image then Some image else None.
Definition read_chunk width (entry:option (list N)) :=
 match entry with Some bytes=>bytes | None=>repeat 0%N width end.
Lemma hole_exact image : stored image=false <-> image=repeat 0%N (length image).
Proof. induction image as [|b rest IH];[simpl;tauto|]. simpl. destruct b.
 - cbn;rewrite IH;split;congruence.
 - cbn;split;discriminate. Qed.
Theorem reads_exactly image : read_chunk (length image) (encode image)=image.
Proof. unfold encode;destruct (stored image) eqn:S;cbn;auto. symmetry;now apply hole_exact. Qed.
Theorem stored_exact image : stored image=true <-> exists b, In b image /\ b<>0%N.
Proof. change (existsb (fun b=>negb (N.eqb b 0)) image=true <-> exists b, In b image /\ b<>0%N).
 rewrite existsb_exists. split;intros (b & I & H);exists b;split;auto;
 rewrite Bool.negb_true_iff,N.eqb_neq in *;assumption. Qed.
(* Zeroing the middle cannot hide nonzero data on either side. *)
Theorem partial_zero_stored prefix count suffix :
 stored (prefix ++ repeat 0%N count ++ suffix)=true <->
 stored prefix=true \/ stored suffix=true.
Proof. unfold stored;rewrite !existsb_app.
 assert (Z: existsb (test_byte policy) (repeat 0%N count)=false)
   by (induction count; simpl; auto).
 rewrite Z;cbn;apply Bool.orb_true_iff. Qed.
Definition fits limit free untouched (images:list (list N)) :=
 let n:=length (filter stored images) in (untouched+n<=?limit) && (n+3<=?free).
Theorem budget_exact limit free untouched images : fits limit free untouched images=true <->
 untouched+length(filter stored images)<=limit /\ length(filter stored images)+3<=free.
Proof. unfold fits;rewrite Bool.andb_true_iff, !PeanoNat.Nat.leb_le;tauto. Qed.

From Stdlib Require Import Strings.String Numbers.DecimalString.
Local Open Scope string_scope.
Definition render t := match t with DifferentFrom v=>"bytes.iter().any(|&b| b != " ++ NilZero.string_of_uint (N.to_uint v) ++ ")" end.
Redirect "sparse-store" Eval vm_compute in render policy.
