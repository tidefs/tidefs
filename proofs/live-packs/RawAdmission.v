(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool Strings.String.
Import ListNotations.
(* A short read or I/O error is absent evidence. The only positive output
   is permission to continue an existing raw probe, not format validity,
   exclusive custody, a pin, or a claim that arbitrary data is safe. *)
Inductive mark := Member | Root | Frame | Pack | Index | PoolLabel.
Definition reserved := [Member;Root;Frame;Pack;Index;PoolLabel].
Definition hit (matches:mark->bool) := existsb matches reserved.
Definition inspect (read:option (mark->bool)) := match read with
| None=>false | Some m=>negb (hit m) end.
Definition allow := forallb inspect.
Lemma hit_any m : hit m=true <-> exists k,m k=true.
Proof. unfold hit;rewrite existsb_exists;split.
- intros [k [_ H]]. now exists k.
- intros [k H]. exists k. split;[unfold reserved;destruct k;simpl;tauto|exact H]. Qed.
Theorem no_unreadable xs : allow xs=true -> ~ In None xs.
Proof. unfold allow;rewrite forallb_forall;intros H I;specialize (H _ I);discriminate. Qed.
Theorem any_copy_vetoes xs m k : In (Some m) xs -> m k=true -> allow xs=false.
Proof.
 intros I H. apply Bool.not_true_is_false. intro A.
 unfold allow in A. apply forallb_forall with (x:=Some m) in A; [|exact I].
 change (negb (hit m)=true) in A. apply negb_true_iff in A.
 assert (hit m=true) as Y by (apply hit_any; now exists k). rewrite Y in A; discriminate. Qed.
(* Both ordinary labels produce the same mark, even when the rest of
   the label does not decode. Neither copy confers raw-export permission. *)
Corollary ordinary_pool_label_veto xs m :
  In (Some m) xs -> m PoolLabel=true -> allow xs=false.
Proof. exact (any_copy_vetoes xs m PoolLabel). Qed.
Local Open Scope string_scope.
Definition term k:= match k with Member=>"prefix == MEMBER" | Root=>"prefix == ROOT" | Frame=>"prefix == FRAME_TAG" | Pack=>"prefix == PACK" | Index=>"prefix == INDEX" | PoolLabel=>"(pool_label_position && prefix.starts_with(&POOL_LABEL_MAGIC))" end.
Set Printing Width 1000000.
Redirect "raw_veto_guard" Eval vm_compute in (concat " || " (map term reserved)).
