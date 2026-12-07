(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List NArith Bool.
Require Import SparseWrite CarryWrite.
Import ListNotations.
(* Prefix and suffix are authenticated neighbours in the same chunk. *)
Theorem trim_exact prefix before suffix : let zeros:=repeat 0%N (length before) in
 let old:=prefix++before++suffix in let new:=prefix++zeros++suffix in
 result (length new) old new (choose (stored new) (bytes_eq before zeros))=new.
Proof. apply overlay_exact. Qed.
Definition publish discard removed staged := negb discard || removed || staged.
Theorem stable_trim removed staged : publish true removed staged=false <-> removed=false /\ staged=false.
Proof. destruct removed,staged;cbn;intuition congruence. Qed.
Theorem write_publishes removed staged : publish false removed staged=true.
Proof. reflexivity. Qed.
Definition after {A} discard removed staged (old next:A) :=
 if publish discard removed staged then next else old.
Theorem trim_receipt {A} (old next:A) : after true false false old next=old.
Proof. reflexivity. Qed.
From Stdlib Require Import Strings.String.
Local Open Scope string_scope.
Definition wire {A}(neg:A->A)(either:A->A->A)(d r s:A) := either (either (neg d) r) s.
Definition render := wire (fun x=>"!"++x) (fun x y=>x++" || "++y) "discard" "removed" "!updates.is_empty()".
Theorem wire_exact d r s : wire negb orb d r s=publish d r s.
Proof. reflexivity. Qed.
Redirect "trim-publish" Eval vm_compute in render.
